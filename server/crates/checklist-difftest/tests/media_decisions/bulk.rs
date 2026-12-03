use crate::{
    harness::{Harness, fault, success},
    identity_fixture::{PROJECT, command_digest, sign_command},
};
use checklist_store_identity::owner::OwnerHeaders;
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use checklist_store_runtime::identity::Mutation;
use serde_json::{Value, json};
use uuid::Uuid;

pub(crate) async fn run(h: &Harness) {
    let (round, ids, mut request) = setup(h).await;
    let wire = prepare(h, &request).await;
    let operation = &wire["data"];
    let args = apply_args(operation);
    let mut trace = json!({});
    let mut choices = BulkChoices {
        h,
        round: &round,
        ids: &ids,
        operation,
        args: &args,
        trace: &mut trace,
    };
    choices.assert_frozen(&request).await;
    let failed = choices.intervene(&request).await;
    choices.refresh_and_reverse(&mut request, failed).await;
    choices.supersede_pending(&mut request).await;
    let list = h
        .query(
            M::DecisionList,
            &json!({"round_id":round["id"],"limit":100}),
            false,
        )
        .await
        .unwrap();
    let rows = list["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|row| row["project_id"] == PROJECT));
    let expected: Value =
        serde_json::from_str(include_str!("../../fixtures/3Gc/bulk.json")).unwrap();
    assert_eq!(trace, expected);
    println!("3Gc frozen bulk {trace}");
}

async fn setup(h: &Harness) -> (Value, Vec<Value>, Value) {
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Frozen choices"}),
        )
        .await;
    let mut ids = Vec::new();
    for title in ["First take", "Second take", "Unselected take"] {
        let item = h
            .author(
                A::ItemCreate,
                &json!({"round_id":round["id"],"title":title,
                    "candidates":[{"slots":[{"slot_id":"text","text":title}]}]}),
            )
            .await;
        ids.push(item["id"].clone());
    }
    let preview = h.preview(&round["id"]).await;
    let published = success(
        h.publish(&super::scenarios::publication(&preview), false)
            .await
            .0,
    )
    .unwrap();
    let request = json!({
        "round_id":round["id"],"expected_revision":published["revision"],
        "observed_context_token":published["observed_context_token"],
        "manifest_id":published["manifest"]["id"],"manifest_digest":published["manifest"]["digest"],
        "disposition":"accepted",
        "items":[entry(h,&round["id"],&ids[1]).await,entry(h,&round["id"],&ids[0]).await]
    });
    (round, ids, request)
}

async fn prepare(h: &Harness, request: &Value) -> Value {
    let prepare = sign_command(&h.fixture, M::BulkPrepare.name(), Some(PROJECT), request).await;
    let wire = h
        .signed_http(M::BulkPrepare, request, &prepare)
        .await
        .unwrap();
    assert_eq!(
        h.signed_http(M::BulkPrepare, request, &prepare)
            .await
            .unwrap(),
        wire
    );
    wire
}

struct BulkChoices<'a> {
    h: &'a Harness,
    round: &'a Value,
    ids: &'a [Value],
    operation: &'a Value,
    args: &'a Value,
    trace: &'a mut Value,
}

struct FailedChunk {
    later: Value,
    failed: Value,
    failed_sign: SignedChunk,
}

impl BulkChoices<'_> {
    async fn assert_frozen(&mut self, request: &Value) {
        let Self {
            h,
            ids,
            operation,
            args,
            trace,
            ..
        } = self;
        let original = &operation["chunks"][0];
        let unknown_id = Uuid::new_v4().to_string();
        let unknown = SignedChunk::with_id(h, &unknown_id, args).await;
        assert_eq!(
            unknown.apply(h, args).await.unwrap_err(),
            "COMMAND_ADMISSION_REQUIRED"
        );
        assert!(
            !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT FROM checklist.commands WHERE command_id=$1)",
            )
            .bind(unknown_id)
            .fetch_one(&h.fixture.pool)
            .await
            .unwrap()
        );
        trace["frozen_order"] = json!(
            operation["selection"] == request["items"]
                && original["items"] == request["items"]
                && operation["selected_item_ids"] == json!([ids[1], ids[0]])
                && operation["uncommitted_item_ids"] == operation["selected_item_ids"]
        );
        trace["different_uuid"] = json!(h.decide(M::BulkApply, args).await.unwrap_err());
        assert_eq!(
            h.worker_command(M::BulkPrepare, request).await.unwrap_err(),
            "FORBIDDEN"
        );
        assert_eq!(
            h.query(M::BulkGet, &json!({"operation_id":operation["id"]}), true)
                .await
                .unwrap_err(),
            "FORBIDDEN"
        );
    }

    async fn intervene(&mut self, request: &Value) -> FailedChunk {
        let Self {
            h,
            round,
            ids,
            operation,
            args,
            trace,
        } = self;
        let original = &operation["chunks"][0];
        let mut later = request.clone();
        later["disposition"] = json!("needs_look");
        later["items"] = json!([request["items"][1].clone()]);
        later["items"][0]
            .as_object_mut()
            .unwrap()
            .remove("winner_id");
        let intervention = h.decide(M::Decide, &later).await.unwrap();
        let failed_sign = SignedChunk::new(h, original, args).await;
        let failed = failed_sign.apply(h, args).await.unwrap();
        trace["failed_chunk"] = failed["chunk"]["error"]["code"].clone();
        assert_eq!(failed["chunk"]["state"], "failed");
        assert_eq!(
            failed["chunk"]["failed_item_ids"],
            operation["selected_item_ids"]
        );
        assert_eq!(failed["decisions"], json!([]));
        assert_eq!(
            h.read_item(&round["id"], &ids[1]).await["last_decision_id"],
            Value::Null
        );
        assert_eq!(
            h.read_item(&round["id"], &ids[0]).await["last_decision_id"],
            intervention["decisions"][0]["id"]
        );
        assert_failed_chunk_immutable(h, operation, &failed, original).await;

        FailedChunk {
            later,
            failed,
            failed_sign,
        }
    }

    async fn refresh_and_reverse(&mut self, request: &mut Value, failure: FailedChunk) {
        let Self {
            h,
            round,
            ids,
            operation,
            args,
            trace,
        } = self;
        let FailedChunk {
            later,
            failed,
            failed_sign,
        } = failure;
        request["items"][1] = entry(h, &round["id"], &ids[0]).await;
        request["supersedes_operation_id"] = operation["id"].clone();
        let mut partial = request.clone();
        partial["items"] = json!([request["items"][0].clone()]);
        trace["partial_refresh"] = json!(h.decide(M::BulkPrepare, &partial).await.unwrap_err());
        let refreshed = h.decide(M::BulkPrepare, request).await.unwrap();
        let view = get(h, operation).await;
        assert_eq!(view["superseded_item_ids"], operation["selected_item_ids"]);
        assert_eq!(view["chunk_results"][0]["receipt"], failed["chunk"]);
        trace["failed_replay"] = json!(failed_sign.apply(h, args).await.unwrap() == failed);
        let refreshed_args = apply_args(&refreshed);
        let refreshed_sign = SignedChunk::new(h, &refreshed["chunks"][0], &refreshed_args).await;
        let committed = refreshed_sign.apply(h, &refreshed_args).await.unwrap();
        trace["refreshed"] = committed["chunk"]["state"].clone();
        assert_committed_links(&committed, operation, &refreshed);
        assert_committed_chunk_fenced(h, round, ids, request, &refreshed).await;

        Self::reverse(
            h,
            round,
            &ids[0],
            later,
            (&refreshed_sign, &refreshed_args, &committed),
            trace,
        )
        .await;
    }

    async fn reverse(
        h: &Harness,
        round: &Value,
        item: &Value,
        later: Value,
        refreshed: (&SignedChunk, &Value, &Value),
        trace: &mut Value,
    ) {
        let (refreshed_sign, refreshed_args, committed) = refreshed;
        let mut reversal = entry(h, &round["id"], item).await;
        reversal.as_object_mut().unwrap().remove("winner_id");
        let mut later = later;
        later["items"] = json!([reversal]);
        let reversed = h.decide(M::Decide, &later).await.unwrap();
        trace["successful_replay_preserved_reversal"] = json!(
            refreshed_sign.apply(h, refreshed_args).await.unwrap() == *committed
                && h.read_item(&round["id"], item).await["last_decision_id"]
                    == reversed["decisions"][0]["id"]
        );
    }

    async fn supersede_pending(&mut self, request: &mut Value) {
        let Self {
            h,
            round,
            ids,
            trace,
            ..
        } = self;
        request
            .as_object_mut()
            .unwrap()
            .remove("supersedes_operation_id");
        request["items"] = json!([entry(h, &round["id"], &ids[2]).await]);
        let pending = h.decide(M::BulkPrepare, request).await.unwrap();
        request["supersedes_operation_id"] = pending["id"].clone();
        h.decide(M::BulkPrepare, request).await.unwrap();
        let pending_args = apply_args(&pending);
        let pending_sign = SignedChunk::new(h, &pending["chunks"][0], &pending_args).await;
        trace["old_uncommitted"] = json!(pending_sign.apply(h, &pending_args).await.unwrap_err());
        trace["omitted_pending"] =
            json!(h.read_item(&round["id"], &ids[2]).await["last_decision_id"].is_null());
    }
}

async fn entry(h: &Harness, round: &Value, id: &Value) -> Value {
    let item = h.read_item(round, id).await;
    json!({"item_id":id,"expected_revision":item["revision"],
        "target_id":item["target"]["id"],"review_basis_signature":item["target"]["review_basis_signature"],
        "winner_id":item["target"]["candidate_ids"][0]})
}

fn apply_args(operation: &Value) -> Value {
    json!({"operation_id":operation["id"],"chunk_id":operation["chunks"][0]["id"]})
}

async fn get(h: &Harness, operation: &Value) -> Value {
    h.query(M::BulkGet, &json!({"operation_id":operation["id"]}), false)
        .await
        .unwrap()
}

struct SignedChunk {
    id: String,
    headers: OwnerHeaders,
}

impl SignedChunk {
    async fn new(h: &Harness, chunk: &Value, args: &Value) -> Self {
        Self::with_id(h, chunk["command_id"].as_str().unwrap(), args).await
    }

    async fn with_id(h: &Harness, id: &str, args: &Value) -> Self {
        let command = id.parse::<Uuid>().unwrap();
        let method = M::BulkApply.name();
        let envelope = h
            .fixture
            .service
            .owner_challenge(
                &h.fixture.owner.access_token,
                method,
                Some(PROJECT),
                command,
                command_digest(method, Some(PROJECT), args),
            )
            .await
            .unwrap()
            .envelope;
        let headers = OwnerHeaders {
            device_id: h.fixture.owner.issuer_id.clone(),
            challenge_id: envelope.challenge_id,
            signature: h.fixture.owner_key.sign(&envelope),
        };
        Self {
            id: id.into(),
            headers,
        }
    }

    async fn apply(&self, h: &Harness, args: &Value) -> Result<Value, String> {
        success(
            h.service
                .write(
                    &h.fixture.owner.access_token,
                    M::BulkApply,
                    PROJECT,
                    args,
                    Mutation {
                        command_id: &self.id,
                        admission: None,
                        signature: Some(&self.headers),
                    },
                )
                .await
                .map_err(fault)?,
        )
    }
}

async fn assert_failed_chunk_immutable(
    h: &Harness,
    operation: &Value,
    failed: &Value,
    original: &Value,
) {
    let view = get(h, operation).await;
    assert_eq!(view["chunk_results"][0]["receipt"], failed["chunk"]);
    assert_eq!(view["failed_item_ids"], operation["selected_item_ids"]);
    let changed = sqlx::query(
        "UPDATE checklist.media_records SET details=details || '{\"state\":\"changed\"}'::jsonb
             WHERE project_id=$1 AND family='media_bulk_chunk' AND id=$2",
    )
    .bind(PROJECT)
    .bind(original["id"].as_str().unwrap())
    .execute(&h.fixture.pool)
    .await;
    assert!(changed.is_err());
}

fn assert_committed_links(committed: &Value, operation: &Value, refreshed: &Value) {
    assert_eq!(
        committed["chunk"]["committed_item_ids"],
        operation["selected_item_ids"]
    );
    assert_eq!(
        committed["decisions"][1]["bulk_operation_id"],
        refreshed["id"]
    );
    assert_eq!(
        committed["decisions"][1]["bulk_chunk_id"],
        refreshed["chunks"][0]["id"]
    );
    assert_eq!(
        committed["decisions"][1]["bulk_command_id"],
        refreshed["chunks"][0]["command_id"]
    );
    assert!(
        committed["decisions"][1]["record_references"]
            .as_array()
            .unwrap()
            .contains(&json!({"type":"media_bulk_operation","id":refreshed["id"],"revision":1}))
    );
}

async fn assert_committed_chunk_fenced(
    h: &Harness,
    round: &Value,
    ids: &[Value],
    request: &mut Value,
    refreshed: &Value,
) {
    assert_eq!(
        h.decide(M::BulkPrepare, request).await.unwrap_err(),
        "REVISION_CONFLICT"
    );
    request["items"] = json!([
        entry(h, &round["id"], &ids[1]).await,
        entry(h, &round["id"], &ids[0]).await
    ]);
    request["supersedes_operation_id"] = refreshed["id"].clone();
    assert_eq!(
        h.decide(M::BulkPrepare, request).await.unwrap_err(),
        "MEDIA_BULK_COMMITTED"
    );
}
