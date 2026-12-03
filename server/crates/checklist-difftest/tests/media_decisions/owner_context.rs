use crate::{
    harness::{Harness, success},
    identity_fixture::{PROJECT, sign_command},
    scenarios::publication,
};
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use checklist_store_media_intake::Method as P;
use serde_json::{Value, json};

pub(crate) async fn check() {
    let h = Harness::new().await;
    h.seed_type().await;
    let round = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Draft review"}),
        )
        .await;
    let round = &round["id"];
    for title in ["First item", "Second item"] {
        h.author(
            A::ItemCreate,
            &json!({"round_id":round,"title":title,
            "candidates":[{"slots":[{"slot_id":"text","text":title}]}]}),
        )
        .await;
    }
    let previous = publication(&h.preview(round).await);
    revise_and_approve_context(&h, round, &previous).await;
    let confirmed = publication(&h.preview(round).await);
    assert_confirmed_targets(&h, round, &confirmed).await;
    assert_failed_publication_is_atomic(&h, round, &previous, &confirmed).await;
    let published = publish_confirmed(&h, round, &confirmed).await;
    assert_published_items(&h, round, &confirmed, &published).await;
    h.assert_one_manifest(round).await;
}

async fn draft(h: &Harness) -> Value {
    h.author(
        A::RoundCreate,
        &json!({"type_id":"fixture-text","title":"Draft"}),
    )
    .await["id"]
        .clone()
}

fn text(text: &str) -> Value {
    json!([{"slots":[{"slot_id":"text","text":text}]}])
}

async fn publish_args(h: &Harness, round: &Value, staged: bool, omit_last: bool) -> Value {
    let preview = h.preview(round).await;
    let mut args = publication(&preview);
    args["items"].as_array_mut().unwrap().retain(|selection| {
        preview["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["item_id"] == selection["item_id"] && row["publication_ready"] == true)
    });
    if omit_last {
        args["items"].as_array_mut().unwrap().pop().unwrap();
    }
    if staged {
        let items = args.as_object_mut().unwrap().remove("items").unwrap();
        let response = h
            .intake
            .read(
                &h.fixture.owner.access_token,
                P::PublicationPreview,
                PROJECT,
                &json!({"round_id":round, "selection_items":items}),
            )
            .await
            .unwrap()
            .data;
        assert_eq!(
            response["round"]["observed_context_token"],
            args["observed_context_token"]
        );
        args["selection"] = response["selection"].clone();
    }
    args
}

pub(crate) async fn ready_set(staged: bool) {
    let h = Harness::new().await;
    h.seed_type().await;
    let round = draft(&h).await;
    h.author(
        A::ItemCreate,
        &json!({"round_id":round,"title":"A","candidates":text("A")}),
    )
    .await;
    let only_a = h.header(&round, false).await;
    let b = h
        .author(A::ItemCreate, &json!({"round_id":round,"title":"B"}))
        .await;
    assert_ready_page_selection(&h, &round).await;
    let (h_confirmed, now_ready) = reject_stale_publication(&h, &round, &b, staged).await;
    assert_old_ready_token_refused(&h, &round, &only_a, h_confirmed).await;
    publish_after_removing_candidate(&h, &round, &b, &now_ready, staged).await;
}

pub(crate) async fn inline_evidence() {
    let h = Harness::new().await;
    h.seed_type().await;
    let round = draft(&h).await;
    let item = h.author(A::ItemCreate, &json!({
        "round_id":round,"title":"Exact inline candidate", "candidates":text("Crème\0\r\n🧪")
    })).await;
    let read = || async { h.read_item(&round, &item["id"]).await };
    let draft = read().await;
    assert_inline_evidence(&draft);
    let args = publish_args(&h, &round, false, false).await;
    let published = success(h.publish(&args, false).await.0).unwrap();
    let item = read().await;
    assert_inline_evidence(&item);
    assert_eq!(
        item["target"]["published_from_target_id"],
        draft["target"]["id"]
    );
    assert_eq!(
        item["target"]["review_basis_signature"],
        draft["target"]["review_basis_signature"]
    );
    let decision = h.decide(M::Decide, &json!({
        "round_id":round,"expected_revision":published["revision"],
        "observed_context_token":published["observed_context_token"],
        "manifest_id":published["manifest"]["id"],"manifest_digest":published["manifest"]["digest"],
        "disposition":"accepted","items":[{
            "item_id":item["id"],"expected_revision":item["revision"],"target_id":item["target"]["id"],
            "review_basis_signature":item["target"]["review_basis_signature"],
            "winner_id":item["inline_evidence"][0]["candidate_id"]
        }]
    })).await.unwrap();
    assert_eq!(decision["decisions"][0]["disposition"], "accepted");
}

async fn revise_and_approve_context(h: &Harness, round: &Value, previous: &Value) {
    sqlx::query("UPDATE checklist.projects SET revision=revision+1,
         details=details || jsonb_build_object('brief','Synthetic revised context','brief_revision',revision+1)
         WHERE id=$1").bind(PROJECT).execute(&h.fixture.pool).await.unwrap();
    let header = h.header(round, false).await;
    assert_eq!(header["project_context_approval_required"], true);
    assert_eq!(header["context_attention"], false);
    let target = &header["project_context_approval"];
    assert!(
        target["body"]
            .as_str()
            .unwrap()
            .contains("Synthetic revised context")
    );
    let approval = json!({"kind":"project","expected_project_revision":target["project_revision"],
        "context_id":target["id"],"context_sha256":target["sha256"],"round_id":round,
        "expected_round_revision":header["revision"],"observed_context_token":header["observed_context_token"]});
    assert_stale_context_rejected(h, &approval, &header).await;
    assert_eq!(
        success(h.publish(previous, false).await.0).unwrap_err(),
        "MEDIA_PROJECT_CONTEXT_REQUIRED"
    );
    let approved = h.decide(M::ContextApprove, &approval).await.unwrap();
    assert_eq!(approved["signature"], target["sha256"]);
    reconcile_approved_context(h, round).await;
}

async fn assert_confirmed_targets(h: &Harness, round: &Value, confirmed: &Value) {
    for selection in confirmed["items"].as_array().unwrap() {
        let read = h.read_item(round, &selection["item_id"]).await;
        assert_eq!(read["target"]["id"], selection["target_id"]);
        assert_eq!(
            read["target"]["review_basis_signature"],
            selection["review_basis_signature"]
        );
    }
}

async fn publish_confirmed(h: &Harness, round: &Value, confirmed: &Value) -> Value {
    let mut worker = confirmed.clone();
    worker["observed_context_token"] =
        h.header(round, true).await["observed_context_token"].clone();
    assert_eq!(
        success(h.publish(&worker, true).await.0).unwrap_err(),
        "HUMAN_CHANNEL_REQUIRED"
    );
    let (lost, command) = h.commit_publication(confirmed, false).await;
    assert!(lost.is_none());
    let published = success(h.publication_receipt(&command, false).await).unwrap();
    assert_eq!(
        success(h.publication_receipt(&command, false).await).unwrap(),
        published
    );
    assert_eq!(published["manifest"]["item_count"], 2);
    published
}

async fn assert_published_items(h: &Harness, round: &Value, confirmed: &Value, published: &Value) {
    for (index, selection) in confirmed["items"].as_array().unwrap().iter().enumerate() {
        let item = h.read_item(round, &selection["item_id"]).await;
        assert_eq!(item["published"], true);
        assert_eq!(
            item["target"]["published_from_target_id"],
            selection["target_id"]
        );
        assert_eq!(
            item["target"]["review_basis_signature"],
            selection["review_basis_signature"]
        );
        if index == 0 {
            let decision = h.decide(M::Decide, &json!({
                "round_id":round,"expected_revision":published["revision"],
                "observed_context_token":published["observed_context_token"],
                "manifest_id":published["manifest"]["id"],"manifest_digest":published["manifest"]["digest"],
                "disposition":"accepted","items":[{
                    "item_id":item["id"],"expected_revision":item["revision"],"target_id":item["target"]["id"],
                    "review_basis_signature":item["target"]["review_basis_signature"],
                    "winner_id":item["target"]["candidate_ids"][0]
                }]
            })).await.unwrap();
            assert_eq!(decision["decisions"][0]["disposition"], "accepted");
            assert_eq!(decision["decisions"][0]["origin"], "human_ui");
        }
    }
}

async fn assert_ready_page_selection(h: &Harness, round: &Value) {
    let page = async |cursor: Option<&Value>| {
        let mut args = json!({"round_id":round,"limit":1});
        if let Some(cursor) = cursor {
            args["cursor"] = cursor.clone();
        }
        h.intake
            .read(
                &h.fixture.owner.access_token,
                P::PublicationPreview,
                PROJECT,
                &args,
            )
            .await
            .unwrap()
            .data
    };
    let first = page(None).await;
    assert_eq!(first["has_more"], true);
    assert!(first["selection"].is_null());
    let second = page(Some(&first["next_cursor"])).await;
    assert_eq!(second["has_more"], false);
    assert_eq!(
        second["round"]["observed_context_token"],
        first["round"]["observed_context_token"]
    );
    assert_eq!(second["selection"]["item_count"], 1);
    assert!(second["next_cursor"].is_null());
}

async fn reject_stale_publication(
    h: &Harness,
    round: &Value,
    b: &Value,
    staged: bool,
) -> (Value, Value) {
    let h_confirmed = publish_args(h, round, staged, false).await;
    let signed = sign_command(&h.fixture, P::Publish.name(), Some(PROJECT), &h_confirmed).await;
    let command = signed.mutation().command_id.to_owned();
    let receipt = h.admit_signed_publication(&h_confirmed, &signed).await;
    assert!(matches!(
        receipt.outcome,
        checklist_store_admission::ReceiptOutcome::Operation(_)
    ));
    let now_ready = h
        .author(
            A::ItemUpdate,
            &json!({
                "item_id":b["id"],"expected_revision":b["revision"],"candidates":text("B")
            }),
        )
        .await;
    let (receipt, command) = h.finish_publication(receipt, command, false).await;
    let result = match receipt {
        Some(receipt) => success(receipt),
        None => success(h.publication_receipt(&command, false).await),
    };
    assert!(
        matches!(result, Err(ref code) if matches!(code.as_str(),
            "REVISION_CONFLICT" | "MEDIA_CONTEXT_CHANGED" | "MEDIA_BASIS_CHANGED")),
        "stale confirmation published after the second item became ready: {result:?}"
    );
    (h_confirmed, now_ready)
}

async fn publish_after_removing_candidate(
    h: &Harness,
    round: &Value,
    b: &Value,
    now_ready: &Value,
    staged: bool,
) {
    let subset = publish_args(h, round, staged, true).await;
    assert_eq!(
        success(h.publish(&subset, false).await.0).unwrap_err(),
        "MEDIA_BASIS_CHANGED"
    );
    let both = publish_args(h, round, staged, false).await;
    h.author(
        A::ItemUpdate,
        &json!({
            "item_id":b["id"],"expected_revision":now_ready["revision"],"candidates":[]
        }),
    )
    .await;
    let stale = success(h.publish(&both, false).await.0).unwrap_err();
    assert!(matches!(
        stale.as_str(),
        "REVISION_CONFLICT" | "MEDIA_CONTEXT_CHANGED" | "MEDIA_BASIS_CHANGED"
    ));
    assert_eq!(h.header(round, false).await["state"], "draft");
    let current = publish_args(h, round, staged, false).await;
    let published = success(h.publish(&current, false).await.0).unwrap();
    assert_eq!(published["manifest"]["item_count"], 1);
}

fn assert_inline_evidence(item: &Value) {
    let originals = item["inline_evidence"]
        .as_array()
        .expect("inline evidence from ItemGet");
    assert_eq!(originals.len(), 1);
    let original = &originals[0];
    assert_eq!(original["kind"], "inline");
    assert_eq!(original["candidate_id"], item["target"]["candidate_ids"][0]);
    assert_eq!(original["slot_id"], "text");
    assert_eq!(original["target_revision"], item["target"]["revision"]);
    assert_eq!(original["size"], 13);
    assert_eq!(
        original["sha256"],
        "0647586f7414e40a8e5ac6ec1586714b028f610e294af2ccb89865f3922622ce"
    );
}

async fn assert_failed_publication_is_atomic(
    h: &Harness,
    round: &Value,
    previous: &Value,
    confirmed: &Value,
) {
    let mut old_second = confirmed.clone();
    old_second["items"][1]["review_basis_signature"] =
        previous["items"][1]["review_basis_signature"].clone();
    assert_eq!(
        success(h.publish(&old_second, false).await.0).unwrap_err(),
        "MEDIA_BASIS_CHANGED"
    );
    assert_eq!(
        publication(&h.preview(round).await),
        *confirmed,
        "The earlier item write must roll back"
    );
}

async fn assert_old_ready_token_refused(
    h: &Harness,
    round: &Value,
    only_a: &Value,
    h_confirmed: Value,
) {
    let updated = h.header(round, false).await;
    assert_eq!(updated["state"], "draft");
    assert!(only_a["revision"].as_i64() < h_confirmed["expected_revision"].as_i64());
    assert!(updated["revision"].as_i64() > h_confirmed["expected_revision"].as_i64());
    let mut old_token = h_confirmed;
    old_token["expected_revision"] = updated["revision"].clone();
    assert_eq!(
        success(h.publish(&old_token, false).await.0).unwrap_err(),
        "MEDIA_CONTEXT_CHANGED"
    );
}

async fn reconcile_approved_context(h: &Harness, round: &Value) {
    let pending = h.header(round, false).await;
    assert_eq!(pending["context_attention"], true);
    assert_eq!(pending["project_context_approval_required"], false);
    assert_eq!(
        success(
            h.publish(&publication(&h.preview(round).await), false)
                .await
                .0
        )
        .unwrap_err(),
        "MEDIA_CONTEXT_ATTENTION"
    );
    h.decide(M::ContextReconcile, &json!({"round_id":round,"expected_revision":pending["revision"],
        "observed_context_token":pending["observed_context_token"],"attention_ids":pending["attention_ids"],
        "action":"migrate","reason":"Accept the displayed context"})).await.unwrap();
}

async fn assert_stale_context_rejected(h: &Harness, approval: &Value, header: &Value) {
    for field in ["context_id", "context_sha256", "observed_context_token"] {
        let mut stale = approval.clone();
        stale[field] = json!("0".repeat(64));
        assert_eq!(
            h.decide(M::ContextApprove, &stale).await.unwrap_err(),
            "MEDIA_CONTEXT_CHANGED"
        );
    }
    let mut stale = approval.clone();
    stale["expected_round_revision"] = json!(header["revision"].as_i64().unwrap() + 1);
    assert_eq!(
        h.decide(M::ContextApprove, &stale).await.unwrap_err(),
        "REVISION_CONFLICT"
    );
}
