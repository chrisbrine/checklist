//! Live service orchestration `my_work` subject hydration proof (CL-716 B1).

use super::harness::{BoundedEnv, revoke_default_projects};
use crate::identity_fixture::PROJECT;
use checklist_store_activity_service::activity::ChangesQuery;
use checklist_store_identity::Credentials;
use checklist_store_project_service::triages;
use checklist_store_triage::WorkAttribution;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(super) async fn my_work_live_orchestration_group_subjects() {
    let env = BoundedEnv::new().await;
    revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
    let (triage_id, triage_key) =
        start_and_checkpoint_live_triage(&env.fixture.pool, &env.worker_a).await;
    let query = ChangesQuery {
        project: None,
        task: None,
        triage: None,
        scope: Some("my_work"),
        cursor: None,
        limit: Some(50),
    };
    let reply = env.call_changes(&env.worker_a, query).await.unwrap();
    let expected = json!({
        "kind": "triage",
        "id": triage_id,
        "key": triage_key,
        "title": "Live Wave Triage",
        "project_id": PROJECT,
    });
    assert_live_orchestration_items(&reply, &triage_id, &expected);
}

async fn start_and_checkpoint_live_triage(pool: &PgPool, worker: &Credentials) -> (String, String) {
    let created = run_triage_cmd(
        pool,
        worker,
        "triage_create",
        &json!({"name": "Live Wave Triage"}),
    )
    .await;
    let id = created["id"].as_str().expect("triage id").to_owned();
    let key = created["key"].as_str().expect("triage key").to_owned();
    let rev1 = triage_revision(pool, &id).await;
    let start = json!({"triage_id": id, "action": "start", "expected_revision": rev1});
    run_triage_cmd(pool, worker, "triage_orchestrate", &start).await;
    let rev2 = triage_revision(pool, &id).await;
    let cp = json!({
        "triage_id": id,
        "action": "checkpoint",
        "expected_revision": rev2,
        "progress": "Dispatching Pass 38 wave",
    });
    run_triage_cmd(pool, worker, "triage_orchestrate", &cp).await;
    (id, key)
}

fn assert_live_orchestration_items(reply: &Value, triage_id: &str, expected: &Value) {
    let items = reply["changes"].as_array().unwrap();
    let start = items
        .iter()
        .find(|c| {
            c["kind"] == "triage_orchestration_start" && c["source_ref"]["entity_id"] == triage_id
        })
        .unwrap_or_else(|| panic!("missing triage_orchestration_start in {reply}"));
    assert_eq!(start["category"], "ownership");
    assert_eq!(start["actionable"], true);
    assert_eq!(start["source_ref"]["entity_kind"], "group");
    assert!(start["source_ref"].get("triage_id").is_none());
    assert_eq!(&start["subject"], expected, "{start}");

    let cp_group = items
        .iter()
        .find(|c| {
            c["category"] == "edit_group"
                && c["event_kinds"]
                    .as_array()
                    .is_some_and(|ks| ks.iter().any(|k| k == "triage_orchestration_checkpoint"))
        })
        .unwrap_or_else(|| panic!("missing grouped orchestration checkpoint in {reply}"));
    assert_eq!(cp_group["source_refs"][0]["entity_kind"], "group");
    assert_eq!(&cp_group["subject"], expected, "{cp_group}");
}

async fn run_triage_cmd(pool: &PgPool, creds: &Credentials, method: &str, args: &Value) -> Value {
    let mut tx = pool.begin().await.unwrap();
    let generation: i64 = creds.issuer_generation.parse().unwrap();
    let attr = WorkAttribution {
        principal: &creds.issuer_id,
        session: Some((&creds.issuer_id, generation)),
        owner_proof: None,
    };
    let work = triages::fixture::command(
        &mut tx,
        method,
        PROJECT,
        args,
        &json!({}),
        (attr, &Uuid::new_v4().to_string()),
    )
    .await
    .unwrap();
    let outcome = work.outcome;
    checklist_store_events::finish_transaction(tx, work.events, work.wake_jobs)
        .await
        .unwrap();
    outcome
}

async fn triage_revision(pool: &PgPool, triage_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .fetch_one(pool)
    .await
    .unwrap()
}
