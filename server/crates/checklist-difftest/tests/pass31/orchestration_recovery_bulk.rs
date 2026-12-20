//! CL-779 rework: `task_bulk_edit` Triage additions by a re-enrolled orchestrator carry the
//! same resume recovery as a single add (preview rows, `BULK_CONFLICT` rows and MCP next action).

use super::harness::{ALL_CAPS, EPIC_A, Pass31Env, TRIAGE_A};
use super::orchestration_recovery::{container_binding, enroll_container_machine};
use crate::identity_fixture::{Key, PROJECT};
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::BrokerBinding;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

const RECOVERY: &str = "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED";

#[tokio::test]
async fn cl_779_reenrolled_orchestrator_bulk_add_points_at_resume_then_applies() {
    let env = Pass31Env::new().await;
    let (key, machine, binding) = bulk_machine(&env).await;
    let mut lead = env.mcp(&env.fixture.agent(&key, &machine, &binding).await);
    let start = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start",
        "expected_revision": 1});
    env.ok(&mut lead, "triage_orchestrate", start).await;
    let task = loose_ticket(&env, &mut lead).await;

    let reenrolled = env.fixture.agent(&key, &machine, &binding).await;
    let mut lead = env.mcp(&reenrolled);
    let revision = triage_revision(&env).await;
    let resume = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": revision,
        "action": "resume", "reason": "Resume the same verified native conversation"});
    let preview = bulk(&env, &mut lead, &task, true).await;
    assert_recovery_row(&preview["data"]["rows"][0], &resume);

    let refused = bulk_apply(&env, &mut lead, &task, &preview["data"]["rows"][0]).await;
    assert_eq!(refused["isError"], true, "{refused}");
    let refused = &refused["structuredContent"];
    assert_eq!(refused["error"]["code"], "BULK_CONFLICT", "{refused}");
    assert_recovery_row(&refused["error"]["details"]["rows"][0], &resume);
    let next = &refused["recovery"]["next_action"];
    assert_eq!(next["tool"], "triage_orchestrate", "{refused}");
    assert_eq!(next["arguments"], resume, "{refused}");
    assert_eq!(
        triage_revision(&env).await,
        revision,
        "refusals change nothing"
    );

    let resumed = env
        .ok(&mut lead, "triage_orchestrate", next["arguments"].clone())
        .await;
    assert_eq!(
        resumed["data"]["orchestration_connection"], "current",
        "{resumed}"
    );
    let preview = bulk(&env, &mut lead, &task, true).await;
    assert_eq!(preview["data"]["rows"][0]["eligible"], true, "{preview}");
    let applied = bulk_apply(&env, &mut lead, &task, &preview["data"]["rows"][0]).await;
    assert_ne!(applied["isError"], true, "{applied}");
    assert_eq!(member_triage(&env, &task).await.as_deref(), Some(TRIAGE_A));
}

/// A Codex container machine whose orchestrator may also run `task_bulk_edit`
/// (the shared pass31 workers are not granted it).
async fn bulk_machine(env: &Pass31Env) -> (Key, Credentials, BrokerBinding) {
    let capabilities = ALL_CAPS
        .iter()
        .chain(&["task_bulk_edit"])
        .map(|s| (*s).to_owned());
    let binding = BrokerBinding {
        binding_scope: "codex_container".into(),
        conversation: "cl779-bulk-lead".into(),
        ..container_binding("bulk", capabilities)
    };
    enroll_container_machine(env, binding).await
}

/// The refused row keeps its code plus the ready resume of a single add.
fn assert_recovery_row(row: &Value, resume: &Value) {
    assert_eq!(row["code"], RECOVERY, "{row}");
    assert_eq!(row["eligible"], false, "{row}");
    assert_eq!(row["triage_id"], TRIAGE_A, "{row}");
    assert_eq!(
        row["expected_revision"], resume["expected_revision"],
        "{row}"
    );
    assert!(row["orchestrator_session_id"].is_string(), "{row}");
    assert_eq!(row["resume_command"]["arguments"], *resume, "{row}");
}

async fn loose_ticket(env: &Pass31Env, mcp: &mut Mcp) -> String {
    let args = json!({"project_id": PROJECT, "title": "Bulk recovery ticket",
        "brief": "CL-779 bulk fixture", "readiness": "ready", "epic_id": EPIC_A});
    let created = env.ok(mcp, "task_create", args).await;
    created["data"]["id"].as_str().unwrap().to_owned()
}

async fn bulk(env: &Pass31Env, mcp: &mut Mcp, task: &str, preview: bool) -> Value {
    let tasks = json!([{"task_id": task, "expected_revision": ticket_revision(env, task).await}]);
    let args = bulk_args(tasks, preview);
    env.ok(mcp, "task_bulk_edit", args).await
}

async fn bulk_apply(env: &Pass31Env, mcp: &mut Mcp, task: &str, preview_row: &Value) -> Value {
    let tasks = json!([{"task_id": task, "expected_revision": ticket_revision(env, task).await,
        "expected_membership": preview_row["current_membership"]}]);
    env.call(mcp, "task_bulk_edit", bulk_args(tasks, false))
        .await
}

fn bulk_args(tasks: Value, preview: bool) -> Value {
    json!({"project_id": PROJECT, "tasks": tasks, "preview": preview,
        "changes": {"kind": "triage", "triage_id": TRIAGE_A, "action": "add"}})
}

async fn triage_revision(env: &Pass31Env) -> i64 {
    let sql = "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2";
    sqlx::query_scalar(sql)
        .bind(PROJECT)
        .bind(TRIAGE_A)
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap()
}

async fn ticket_revision(env: &Pass31Env, task: &str) -> i64 {
    let sql = "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2";
    sqlx::query_scalar(sql)
        .bind(PROJECT)
        .bind(task)
        .fetch_one(&env.fixture.pool)
        .await
        .unwrap()
}

async fn member_triage(env: &Pass31Env, task: &str) -> Option<String> {
    let sql = "SELECT triage_id::text FROM checklist.triage_memberships
               WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL";
    sqlx::query_scalar(sql)
        .bind(PROJECT)
        .bind(task)
        .fetch_optional(&env.fixture.pool)
        .await
        .unwrap()
}
