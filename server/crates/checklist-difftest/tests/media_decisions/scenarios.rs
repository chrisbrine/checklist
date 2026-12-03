use crate::{
    harness::{Harness, success},
    identity_fixture::{PROJECT, sign_command},
};
use checklist_store_media_authoring::Method as A;
use checklist_store_media_decisions::Method as M;
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "deletion.rs"]
mod deletion;

pub(crate) async fn run(input: &Value) -> Value {
    let h = Harness::new().await;
    h.seed_type().await;
    // Keep each deep phase out of the debug test thread's parent frame.
    Box::pin(crate::bulk::run(&h)).await;
    let (round, item, mut trace) = Box::pin(publish_and_decide(&h, input)).await;
    let canceled = h
        .author(
            A::RoundCancel,
            &json!({"round_id":round["id"],"reason":"Synthetic retirement",
        "expected_revision":h.header(&round["id"],false).await["revision"]}),
        )
        .await;
    Box::pin(deletion::delete_with_fence(
        &h, &canceled, &item, &mut trace,
    ))
    .await;
    Box::pin(deletion::deletion_without_ticket_fences_a_preexisting_store_preview(&h)).await;
    Box::pin(project_context_uses_the_signed_revision(&h)).await;
    Box::pin(crate::captures::check(&h)).await;
    Box::pin(crate::ordering::competing_writers(&h)).await;
    trace
}

pub(super) fn publication(preview: &Value) -> Value {
    let round = &preview["round"];
    let rows = preview["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| {
            json!({
                "item_id":row["item_id"],"expected_revision":row["expected_revision"],
                "target_id":row["target_id"],"review_basis_signature":row["review_basis_signature"]
            })
        })
        .collect::<Vec<_>>();
    json!({"round_id":round["id"],"expected_revision":round["revision"],
        "observed_context_token":round["observed_context_token"],"items":rows})
}

async fn publish_and_decide(h: &Harness, input: &Value) -> (Value, Value, Value) {
    let round_args = json!({"type_id":"fixture-text","title":"Exact owner review"});
    let round = h.author(A::RoundCreate, &round_args).await;
    let item_args = json!({"round_id":round["id"],"title":"Take options","candidates":[
        {"slots":[{"slot_id":"text","text":input["text"][0]}]},
        {"slots":[{"slot_id":"text","text":input["text"][1]}]}
    ]});
    let item = h.author(A::ItemCreate, &item_args).await;
    let mut trace = json!({});
    // The debug build otherwise keeps each extracted phase's future in this frame.
    let reconcile = reconcile_publication_basis(h, &round, &item, input, &mut trace);
    let (initial, ready) = Box::pin(reconcile).await;
    let publish = publish_with_current_basis(h, &round, &initial, &ready, &mut trace);
    let (published, command) = Box::pin(publish).await;
    let current = h.read_item(&round["id"], &item["id"]).await;
    assert_eq!(
        current["target"]["published_from_target_id"],
        ready["items"][0]["target_id"]
    );
    assert_eq!(
        current["target"]["review_basis_signature"],
        ready["items"][0]["review_basis_signature"]
    );
    let args = json!({"round_id":round["id"],"expected_revision":published["revision"],
        "observed_context_token":published["observed_context_token"],"manifest_id":published["manifest"]["id"],
        "manifest_digest":published["manifest"]["digest"],"disposition":"accepted",
        "items":[{"item_id":item["id"],"expected_revision":current["revision"],"target_id":current["target"]["id"],
            "review_basis_signature":current["target"]["review_basis_signature"],"winner_id":current["target"]["candidate_ids"][1]}]});
    let accept = accept_with_owner_proof(h, &args, &ready, &current, &command, &mut trace);
    let accepted = Box::pin(accept).await;
    let changes = Box::pin(replace_decision(h, &round, &item, &accepted, args)).await;
    let follow_up = assert_exact_follow_up(h, &round, &item, &published, &changes, &mut trace);
    Box::pin(follow_up).await;
    Box::pin(assert_rework(h, &round, &item, &changes)).await;
    (round, current, trace)
}

async fn project_context_uses_the_signed_revision(h: &Harness) {
    let brief = "A synthetic project brief that needs exact owner approval.";
    let revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.projects SET revision=revision+1,
        details=details || jsonb_build_object('brief',$2::text,'brief_revision',revision+1)
        WHERE id=$1 RETURNING revision::bigint",
    )
    .bind(PROJECT)
    .bind(brief)
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    let draft = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Project context approval"}),
        )
        .await;
    h.author(
        A::ItemCreate,
        &json!({"round_id":draft["id"],"title":"Ready literal",
        "candidates":[{"slots":[{"slot_id":"text","text":"Pinned brief"}]}]}),
    )
    .await;
    let first = publication(&h.preview(&draft["id"]).await);
    assert_eq!(
        success(h.publish(&first, false).await.0).unwrap_err(),
        "MEDIA_PROJECT_CONTEXT_REQUIRED"
    );
    assert_eq!(
        h.decide(
            M::ContextApprove,
            &json!({"kind":"project","expected_project_revision":revision-1})
        )
        .await
        .unwrap_err(),
        "REVISION_CONFLICT"
    );
    approve_project_revision(h, brief, revision, &draft, &first).await;
}

async fn reconcile_publication_basis(
    h: &Harness,
    round: &Value,
    item: &Value,
    input: &Value,
    trace: &mut Value,
) -> (Value, Value) {
    let initial = publication(&h.preview(&round["id"]).await);
    assert_eq!(initial["items"].as_array().unwrap().len(), 1);
    h.decide(
        M::ContextApprove,
        &json!({"kind":"direction","body":input["instruction"],"round_id":round["id"],
        "item_ids":[item["id"]]}),
    )
    .await
    .unwrap();
    let attention = h.header(&round["id"], false).await;
    let still_pending = publication(&h.preview(&round["id"]).await);
    trace["unreconciled"] = json!(success(h.publish(&still_pending, false).await.0).unwrap_err());
    let reconciliation = h.decide(M::ContextReconcile,&json!({"round_id":round["id"],"expected_revision":attention["revision"],
        "action":"migrate","reason":"Use the exact inspected direction","attention_ids":attention["attention_ids"],
        "observed_context_token":attention["observed_context_token"]})).await.unwrap();
    assert_eq!(reconciliation["attention_ids"], json!([]));
    let ready = publication(&h.preview(&round["id"]).await);
    assert_ne!(
        initial["items"][0]["review_basis_signature"],
        ready["items"][0]["review_basis_signature"]
    );
    (initial, ready)
}

async fn publish_with_current_basis(
    h: &Harness,
    round: &Value,
    initial: &Value,
    ready: &Value,
    trace: &mut Value,
) -> (Value, String) {
    let mut stale = initial.clone();
    stale["expected_revision"] = ready["expected_revision"].clone();
    trace["stale_publication"] = json!(success(h.publish(&stale, false).await.0).unwrap_err());
    let mut unconfirmed_basis = ready.clone();
    unconfirmed_basis["items"][0]["review_basis_signature"] =
        initial["items"][0]["review_basis_signature"].clone();
    assert_eq!(
        success(h.publish(&unconfirmed_basis, false).await.0).unwrap_err(),
        "MEDIA_BASIS_CHANGED"
    );
    assert_eq!(h.header(&round["id"], false).await["state"], "draft");
    let mut worker = ready.clone();
    worker["observed_context_token"] =
        h.header(&round["id"], true).await["observed_context_token"].clone();
    trace["worker_publish"] = json!(success(h.publish(&worker, true).await.0).unwrap_err());
    let (discarded, command) = h.commit_publication(ready, false).await;
    assert!(
        discarded.is_none(),
        "the worker committed without a terminal reply"
    );
    let published = success(h.publication_receipt(&command, false).await).unwrap();
    assert_eq!(
        published,
        success(h.publication_receipt(&command, false).await).unwrap()
    );
    h.assert_one_manifest(&round["id"]).await;
    (published, command)
}

async fn accept_with_owner_proof(
    h: &Harness,
    args: &Value,
    ready: &Value,
    current: &Value,
    command: &str,
    trace: &mut Value,
) -> Value {
    let mut wrong = args.clone();
    wrong["items"][0]["target_id"] = ready["items"][0]["target_id"].clone();
    trace["changed_target"] = json!(h.decide(M::Decide, &wrong).await.unwrap_err());
    trace["worker_decision"] = json!(h.worker_command(M::Decide, args).await.unwrap_err());
    let signed = sign_command(&h.fixture, M::Decide.name(), Some(PROJECT), args).await;
    let wire = h.signed_http(M::Decide, args, &signed).await.unwrap();
    let accepted = &wire["data"]["decisions"][0];
    trace["first_decision"] = accepted["disposition"].clone();
    assert_eq!(accepted["winner_id"], current["target"]["candidate_ids"][1]);
    assert_eq!(accepted["origin"], "human_ui");
    assert_eq!(h.signed_http(M::Decide, args, &signed).await.unwrap(), wire);
    let separate_proofs: i64 = sqlx::query_scalar("SELECT count(DISTINCT challenge_id) FROM checklist.owner_proofs
        WHERE project_id=$1 AND ((command_id=$2 AND action='media_round_publish') OR (command_id=$3 AND action='media_decide'))")
        .bind(PROJECT).bind(command.parse::<Uuid>().unwrap()).bind(signed.mutation().command_id.parse::<Uuid>().unwrap())
        .fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(separate_proofs, 2);
    let wrong_signature = sign_command(&h.fixture, M::Decide.name(), Some(PROJECT), args).await;
    let mut tampered = args.clone();
    tampered["note"] = json!("Changed after signing");
    assert!(
        h.signed_http(M::Decide, &tampered, &wrong_signature)
            .await
            .is_err()
    );

    accepted.clone()
}

async fn replace_decision(
    h: &Harness,
    round: &Value,
    item: &Value,
    accepted: &Value,
    mut args: Value,
) -> Value {
    let display = h
        .author(
            A::RoundCreate,
            &json!({"type_id":"fixture-text","title":"Historical comparison"}),
        )
        .await;
    let reference_item = h
        .author(
            A::ItemCreate,
            &json!({"round_id":display["id"],"title":"Comparison"}),
        )
        .await;
    let query = json!({"round_id":display["id"],"item_id":reference_item["id"],"expanded":true,
        "examples":{"enabled":true,"target_ids":[accepted["target_id"]]}});
    let approved = h.query(M::ApprovedExamples, &query, false).await.unwrap();
    assert_eq!(approved["examples"][0]["decision_id"], accepted["id"]);
    assert_eq!(approved["examples"][0]["grants_current_approval"], false);

    let list = h
        .query(
            M::DecisionList,
            &json!({"round_id":round["id"],"limit":1}),
            true,
        )
        .await
        .unwrap();
    assert_eq!(list["decisions"][0]["decision_id"], accepted["id"]);
    args["disposition"] = json!("changes_requested");
    args["items"][0]["expected_revision"] =
        h.read_item(&round["id"], &item["id"]).await["revision"].clone();
    args["items"][0]
        .as_object_mut()
        .unwrap()
        .remove("winner_id");
    args["items"][0]["none_fit"] = json!(true);
    let changes = h.decide(M::Decide, &args).await.unwrap()["decisions"][0].clone();
    let later = h
        .query(
            M::DecisionList,
            &json!({"round_id":round["id"],"limit":1,"cursor":list["next_cursor"]}),
            true,
        )
        .await
        .unwrap();
    assert_eq!(later["decisions"][0]["decision_id"], changes["id"]);
    assert!(
        h.query(M::ApprovedExamples, &query, false).await.unwrap()["examples"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    changes
}

async fn assert_exact_follow_up(
    h: &Harness,
    round: &Value,
    item: &Value,
    published: &Value,
    changes: &Value,
    trace: &mut Value,
) {
    let mut follow = json!({"round_id":round["id"],"expected_revision":published["revision"],
        "observed_context_token":h.header(&round["id"],true).await["observed_context_token"],
        "manifest_id":published["manifest"]["id"],"manifest_digest":published["manifest"]["digest"],
        "items":[{"item_id":item["id"],"expected_revision":h.read_item(&round["id"], &item["id"]).await["revision"],"decision_id":changes["id"]}],
        "reason":"Improve the same approved scope"});
    let links = success(h.worker_command(M::FollowUp, &follow).await.unwrap()).unwrap();
    trace["changes_follow_up"] = links["links"][0]["state"].clone();
    let reused = success(h.worker_command(M::FollowUp, &follow).await.unwrap()).unwrap();
    assert_eq!(reused["reused_link_ids"][0], links["links"][0]["id"]);
    follow["reason"] = json!("A different follow-up");
    assert_eq!(
        success(h.worker_command(M::FollowUp, &follow).await.unwrap()).unwrap_err(),
        "MEDIA_FOLLOW_UP_EXISTS"
    );
    follow.as_object_mut().unwrap().remove("reason");
    follow["observed_context_token"] = published["observed_context_token"].clone();
    trace["withdraw_linked"] = json!(h.decide(M::Withdraw, &follow).await.unwrap_err());
}

async fn assert_rework(h: &Harness, round: &Value, item: &Value, changes: &Value) {
    let db = &h.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'3gc-draft-status',1,'Queued','queued',1)",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'3gc-rework-epic','ID-E1',1,'Synthetic rework')",
    )
    .bind(PROJECT)
    .execute(db)
    .await
    .unwrap();
    let preview = h
        .query(
            M::ReworkPreview,
            &json!({"round_id":round["id"],"epic_id":"3gc-rework-epic",
        "items":[{"item_id":item["id"]}]}),
            false,
        )
        .await
        .unwrap();
    let rework = json!({"round_id":round["id"],"expected_revision":preview["expected_revision"],
        "observed_context_token":preview["observed_context_token"],"manifest_id":preview["manifest_id"],
        "manifest_digest":preview["manifest_digest"],"epic_id":preview["epic_id"],"preview_digest":preview["preview_digest"],
        "items":[{"item_id":item["id"],"expected_revision":preview["items"][0]["expected_revision"],"decision_id":changes["id"]}]});
    let created = h.decide(M::ReworkCreate, &rework).await.unwrap();
    let key = created["created_task_ids"][0].as_str().unwrap();
    let draft: bool = sqlx::query_scalar(
        "SELECT readiness='draft' AND assigned_session_id IS NULL AND NOT assigned_owner
        FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(key)
    .fetch_one(db)
    .await
    .unwrap();
    assert!(draft);
    let replay = h.decide(M::ReworkCreate, &rework).await.unwrap();
    assert_eq!(replay["links"][0]["id"], created["links"][0]["id"]);
    assert_eq!(replay["created_task_ids"], json!([]));
}

async fn approve_project_revision(
    h: &Harness,
    brief: &str,
    revision: i64,
    draft: &Value,
    first: &Value,
) {
    let exact = h
        .decide(
            M::ContextApprove,
            &json!({"kind":"project","expected_project_revision":revision}),
        )
        .await
        .unwrap();
    assert_eq!(exact["approved_context"]["brief"], brief);
    assert_eq!(exact["project_revision"], revision);
    let head = h.header(&draft["id"], false).await;
    h.decide(M::ContextReconcile,&json!({"round_id":draft["id"],"expected_revision":head["revision"],
        "observed_context_token":head["observed_context_token"],"attention_ids":head["attention_ids"],
        "action":"migrate","reason":"Approve this exact project scope for the Draft"})).await.unwrap();
    let final_preview = publication(&h.preview(&draft["id"]).await);
    assert_ne!(
        first["items"][0]["review_basis_signature"],
        final_preview["items"][0]["review_basis_signature"]
    );
    assert_eq!(
        success(h.publish(&final_preview, false).await.0).unwrap()["state"],
        "open"
    );
}
