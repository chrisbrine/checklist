//! Live service orchestration `my_work` subject hydration proof (CL-716 B1).

use super::harness::{BoundedEnv, revoke_default_projects};
use super::isolation::my_work;
use crate::identity_fixture::PROJECT;
use checklist_store_identity::Credentials;
use checklist_store_project_service::triages;
use checklist_store_triage::WorkAttribution;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

pub(super) async fn my_work_live_orchestration_group_subjects() {
    let env = BoundedEnv::new().await;
    revoke_default_projects(&env.fixture.pool, &env.worker_a.issuer_id).await;
    revoke_default_projects(&env.fixture.pool, &env.worker_b.issuer_id).await;
    let pool = &env.fixture.pool;
    let created = run_triage_cmd(
        pool,
        &env.worker_a,
        "triage_create",
        &json!({"name": "Live Wave Triage"}),
    )
    .await;
    let (triage_id, triage_key) = (
        created["id"].as_str().expect("triage id").to_owned(),
        created["key"].as_str().expect("triage key").to_owned(),
    );
    orchestrate(pool, &env.worker_a, &triage_id, "start", None).await;
    let cp = Some(("progress", "Dispatching Pass 38 wave"));
    orchestrate(pool, &env.worker_a, &triage_id, "checkpoint", cp).await;
    seed_triage_member_ticket(pool, &triage_id).await;
    let expected = json!({
        "kind": "triage", "id": triage_id, "key": triage_key,
        "title": "Live Wave Triage", "project_id": PROJECT,
    });
    let query = my_work(None, None, 50);
    let reply_a = env.call_changes(&env.worker_a, query).await.unwrap();
    assert_live_orchestration_items(&reply_a, &triage_id, &expected);

    let reason = Some(("reason", "Handing off live wave orchestration"));
    orchestrate(pool, &env.worker_b, &triage_id, "takeover", reason).await;
    orchestrate(pool, &env.worker_b, &triage_id, "finish", None).await;
    // Start a follow-up wave so `my_work` scopes the triage for `worker_a`
    // and hydrates the recorded takeover and finish `group` events.
    orchestrate(pool, &env.worker_a, &triage_id, "start", None).await;
    let query = my_work(None, None, 50);
    let reply_after = env.call_changes(&env.worker_a, query).await.unwrap();
    let kinds = [
        "triage_orchestration_takeover",
        "triage_orchestration_finish",
    ];
    for kind in kinds {
        assert_ownership_event(&reply_after, &triage_id, kind, &expected);
    }
}

async fn seed_triage_member_ticket(pool: &PgPool, triage_id: &str) {
    let tid = Uuid::parse_str(triage_id).expect("triage UUID");
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES('project-identity','active',1,'Active','active',1) ON CONFLICT DO NOTHING;
         INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES('project-identity','orch-epic','OR-E1',1,'Orch Epic') ON CONFLICT DO NOTHING;
         INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
         VALUES('project-identity','orch-task','OR-1',1,'orch-epic','active','Keep Triage Non-Empty','ready');
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         VALUES('project-identity','orch-membership',1,'{tid}','orch-task',clock_timestamp());"
    )))
    .execute(pool)
    .await
    .unwrap();
}

async fn orchestrate(
    pool: &PgPool,
    creds: &Credentials,
    triage_id: &str,
    action: &str,
    extra: Option<(&str, &str)>,
) {
    let rev: i64 = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(triage_id)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut args = json!({"triage_id": triage_id, "action": action, "expected_revision": rev});
    if let Some((key, val)) = extra {
        args[key] = json!(val);
    }
    run_triage_cmd(pool, creds, "triage_orchestrate", &args).await;
}

fn assert_ownership_event(reply: &Value, triage_id: &str, kind: &str, expected: &Value) {
    let items = reply["changes"].as_array().unwrap();
    let item = items
        .iter()
        .find(|c| c["kind"] == kind && c["source_ref"]["entity_id"] == triage_id)
        .unwrap_or_else(|| panic!("missing {kind} in {reply}"));
    assert_eq!(item["category"], "ownership");
    assert_eq!(item["actionable"], true);
    assert_eq!(item["source_ref"]["entity_kind"], "group");
    assert!(item["source_ref"].get("triage_id").is_none());
    assert_eq!(&item["subject"], expected, "{item}");
}

fn assert_live_orchestration_items(reply: &Value, triage_id: &str, expected: &Value) {
    assert_ownership_event(reply, triage_id, "triage_orchestration_start", expected);
    let items = reply["changes"].as_array().unwrap();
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
