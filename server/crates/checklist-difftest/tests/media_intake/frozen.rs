use crate::identity_fixture::{OTHER_PROJECT, PROJECT};
use crate::{
    FIXTURE,
    commands::{capture, confirm, publication},
    harness::{Harness, User},
};
use checklist_store::media_intake::Method::*;
use serde_json::{Map, Value, json};

pub(crate) async fn frozen() {
    let h = Harness::new(|_| None).await;
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    let mut trace = Map::new();
    let round = h.create_round("Frozen intake").await;
    let round_id = round["id"].as_str().unwrap();
    let initial = preview_frozen_rows(&h, round_id, &fixture, &mut trace).await;
    let intake = initial["id"].as_str().unwrap();
    let revised = revise_frozen_plan(&h, &initial, intake, &mut trace).await;
    capture_previewed_rows(&h, round_id, &initial, &revised, &mut trace).await;
    assert_old_plan_immutable(&h, &initial).await;
    let preview = assert_publication_context_and_basis(&h, round_id, &mut trace).await;
    publish_and_check_manifest(&h, round_id, &preview, &mut trace).await;
    publish_literal_tsv(&h, &fixture, &mut trace).await;
    for (key, value) in &trace {
        assert_eq!(*value, fixture["trace"][key], "{key}");
    }
    assert_eq!(trace.len(), 11);
    println!(
        "3Gb frozen trace SHA-256 {}",
        checklist_domain::media_authoring::sha256(&serde_json::to_vec(&trace).unwrap())
    );
}

async fn revise_frozen_plan(
    h: &Harness,
    initial: &Value,
    intake: &str,
    trace: &mut Map<String, Value>,
) -> Value {
    let first = initial["rows"][0]["id"].clone();
    let duplicate = initial["rows"][2]["id"].clone();
    let premature = capture(initial, json!([first]));
    trace.insert(
        "capture_before_confirm".into(),
        json!(
            h.command(User::Worker, Capture, &premature)
                .await
                .unwrap_err()
        ),
    );
    // Older persisted heads can use the immutable plan envelope without the compact header.
    sqlx::query("UPDATE checklist.media_records SET details=details-'plan_info' WHERE id=$1 AND family='media_intake'")
        .bind(intake).execute(&h.fixture.pool).await.unwrap();
    let moved = h
        .get(User::Worker, PROJECT, &json!({"intake_id":intake}))
        .await
        .unwrap();
    assert_eq!(moved["plan"], initial["plan"]);
    let revised = h
        .command(
            User::Worker,
            Revise,
            &json!({"intake_id":intake,"expected_revision":initial["revision"],
        "resolutions":[{"row_id":duplicate,"disposition":"skip"}]}),
        )
        .await
        .unwrap();
    assert_ne!(initial["plan_id"], revised["plan_id"]);
    assert_ne!(initial["plan"]["digest"], revised["plan"]["digest"]);
    assert_eq!(initial["row_ids"], revised["row_ids"]);
    assert_eq!(
        h.command(
            User::Worker,
            Confirm,
            &json!({"intake_id":intake,"expected_revision":revised["revision"],
        "plan_id":initial["plan_id"],"plan_digest":initial["plan"]["digest"]})
        )
        .await
        .unwrap_err(),
        "MEDIA_PLAN_REQUIRED"
    );
    revised
}

async fn capture_previewed_rows(
    h: &Harness,
    round_id: &str,
    initial: &Value,
    revised: &Value,
    trace: &mut Map<String, Value>,
) {
    let first = initial["rows"][0]["id"].clone();
    let second = initial["rows"][1]["id"].clone();
    let duplicate = initial["rows"][2]["id"].clone();
    let fourth = initial["rows"][3]["id"].clone();
    let confirmed = h
        .command(User::Worker, Confirm, &confirm(revised))
        .await
        .unwrap();
    trace.insert(
        "capture_duplicates".into(),
        json!(
            h.command(
                User::Worker,
                Capture,
                &capture(&confirmed, json!([first, first]))
            )
            .await
            .unwrap_err()
        ),
    );
    let partial = h
        .command(User::Worker, Capture, &capture(&confirmed, json!([first])))
        .await
        .unwrap();
    trace.insert("partial".into(), partial["state"].clone());

    let preview = h.preview(User::Owner, round_id).await.unwrap();
    let only_captured = publication(&preview);
    trace.insert(
        "publish_incomplete".into(),
        json!(
            h.command(User::Owner, Publish, &only_captured)
                .await
                .unwrap_err()
        ),
    );
    let captured = h
        .command(
            User::Worker,
            Capture,
            &capture(&partial, json!([fourth, second])),
        )
        .await
        .unwrap();
    trace.insert("ready".into(), captured["state"].clone());
    assert_eq!(
        captured["committed_row_ids"],
        json!([first, second, fourth])
    );
    assert_eq!(captured["skipped_row_ids"], json!([duplicate]));
    assert_eq!(
        captured["rows"][0]["mapping_revision"],
        revised["rows"][0]["mapping_revision"]
    );
}

async fn assert_old_plan_immutable(h: &Harness, initial: &Value) {
    let old_plan: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.media_records WHERE id=$1 AND family='media_intake_plan'",
    )
    .bind(initial["plan_id"].as_str().unwrap())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    assert_eq!(old_plan["rows"][2]["disposition"], "unresolved");
    let immutable = sqlx::query("UPDATE checklist.media_records SET details='{}' WHERE id=$1")
        .bind(initial["plan_id"].as_str().unwrap())
        .execute(&h.fixture.pool)
        .await;
    assert!(immutable.is_err());
}

async fn assert_publication_context_and_basis(
    h: &Harness,
    round_id: &str,
    trace: &mut Map<String, Value>,
) -> Value {
    let preview = h.preview(User::Owner, round_id).await.unwrap();
    sqlx::query(r#"UPDATE checklist.projects SET details=details||'{"brief":"Synthetic project context"}'::jsonb WHERE id=$1"#)
        .bind(PROJECT).execute(&h.fixture.pool).await.unwrap();
    assert_eq!(
        h.command(User::Owner, Publish, &publication(&preview))
            .await
            .unwrap_err(),
        "MEDIA_PROJECT_CONTEXT_REQUIRED"
    );
    sqlx::query("UPDATE checklist.projects SET details=details-'brief' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let mut bad = publication(&preview);
    bad["items"][0]["review_basis_signature"] = json!("0".repeat(64));
    trace.insert(
        "stale_basis".into(),
        json!(h.command(User::Owner, Publish, &bad).await.unwrap_err()),
    );
    assert_eq!(
        h.preview(User::Owner, round_id).await.unwrap()["round"]["state"],
        "draft"
    );

    preview
}

async fn publish_and_check_manifest(
    h: &Harness,
    round_id: &str,
    preview: &Value,
    trace: &mut Map<String, Value>,
) {
    let publish = publication(preview);
    let signed = h.sign(User::Owner, Publish, &publish).await;
    let queued = h
        .send(User::Owner, Publish, &publish, &signed)
        .await
        .unwrap();
    assert_eq!(queued["command_outcome"], "accepted");
    let pending = h.start(User::Owner, Publish, &queued).await;
    h.finish(Publish, pending).await.unwrap();
    let recovered = h
        .send(User::Owner, Publish, &publish, &signed)
        .await
        .unwrap();
    assert_eq!(queued["operation_id"], recovered["operation_id"]);
    let replayed = h
        .send(User::Owner, Publish, &publish, &signed)
        .await
        .unwrap();
    assert_eq!(recovered, replayed);
    let round = &replayed["data"];
    trace.insert("published".into(), round["state"].clone());
    let manifest: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.media_records WHERE id=$1 AND family='media_round_manifest'",
    )
    .bind(round["manifest_id"].as_str().unwrap())
    .fetch_one(&h.fixture.pool)
    .await
    .unwrap();
    trace.insert(
        "published_items".into(),
        json!(manifest["items"].as_array().unwrap().len()),
    );
    assert_eq!(manifest["items"].as_array().unwrap().len(), 3);
    let manifests: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.media_records WHERE family='media_round_manifest' AND round_id=$1")
        .bind(round_id).fetch_one(&h.fixture.pool).await.unwrap();
    assert_eq!(manifests, 1);
}

async fn publish_literal_tsv(h: &Harness, fixture: &Value, trace: &mut Map<String, Value>) {
    let tsv_round = h.create_round("Literal TSV").await;
    let tsv_round = tsv_round["id"].as_str().unwrap();
    let tsv_input = json!({"round_id":tsv_round,"tsv":fixture["tsv"],"mapping":{"input":"tsv","assignments":[
        {"field_id":"votes","source":{"kind":"column","column_id":"votes"}}]}});
    let tsv = h.command(User::Worker, Preview, &tsv_input).await.unwrap();
    assert_eq!(tsv["rows"][0]["metadata"]["votes"], 2.5);
    assert_eq!(tsv["rows"][0]["title"], "Literal");
    let tsv = h
        .command(User::Worker, Confirm, &confirm(&tsv))
        .await
        .unwrap();
    let tsv = h
        .command(
            User::Worker,
            Capture,
            &capture(&tsv, tsv["row_ids"].clone()),
        )
        .await
        .unwrap();
    assert_eq!(tsv["state"], "captured");
    let view = h.preview(User::Owner, tsv_round).await.unwrap();
    let mut worker_args = publication(&view);
    let worker_view = h.worker_round(User::Worker, tsv_round).await;
    worker_args["observed_context_token"] = worker_view["observed_context_token"].clone();
    trace.insert(
        "owner_only_worker".into(),
        json!(
            h.command(User::Worker, Publish, &worker_args)
                .await
                .unwrap_err()
        ),
    );
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes='allowed' WHERE id=$1")
        .bind(PROJECT)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
    let worker_result = h
        .command(User::Worker, Publish, &worker_args)
        .await
        .unwrap();
    trace.insert("allowed_worker".into(), worker_result["state"].clone());
}

async fn preview_frozen_rows(
    h: &Harness,
    round_id: &str,
    fixture: &Value,
    trace: &mut Map<String, Value>,
) -> Value {
    let initial = h
        .command(
            User::Worker,
            Preview,
            &json!({"round_id":round_id,"text":fixture["text"]}),
        )
        .await
        .unwrap();
    let intake = initial["id"].as_str().unwrap();
    assert_eq!(initial["rows"][0]["sha256"], fixture["sha256_first"]);
    assert_eq!(initial["rows"][1]["source_index"], 1);
    assert_eq!(initial["rows"][3]["source_index"], 4);
    trace.insert(
        "duplicate_status".into(),
        initial["rows"][2]["status"].clone(),
    );
    assert_eq!(
        h.get(User::Peer, PROJECT, &json!({"intake_id":intake}))
            .await
            .unwrap_err(),
        "FORBIDDEN"
    );
    assert!(
        h.get(User::Owner, OTHER_PROJECT, &json!({"intake_id":intake}))
            .await
            .is_err()
    );

    initial
}
