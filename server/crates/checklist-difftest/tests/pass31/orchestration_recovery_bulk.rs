//! CL-779 / CL-796: `task_bulk_edit` Triage add/remove by a re-enrolled orchestrator carry the
//! same resume recovery as single-ticket calls, and `task_bulk_undo` of an add refuses on an
//! orchestrated Triage.

use super::harness::{ALL_CAPS, EPIC_A, Pass31Env, TRIAGE_A};
use super::orchestration_recovery::{container_binding, enroll_container_machine};
use crate::identity_fixture::{Key, PROJECT};
use checklist_client::commands::mcp::Mcp;
use checklist_domain::identity::BrokerBinding;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};

const RECOVERY: &str = "TRIAGE_ORCHESTRATION_RECOVERY_REQUIRED";

#[checklist_test_pg::pg_test]
async fn cl_779_reenrolled_orchestrator_bulk_add_points_at_resume_then_applies() {
    let env = Pass31Env::new().await;
    let (key, machine, binding, _lead, task) = setup_orchestrated_bulk(&env).await;

    let reenrolled = env.fixture.agent(&key, &machine, &binding).await;
    let mut lead = env.mcp(&reenrolled);
    let next = assert_bulk_recovery_refused(&env, &mut lead, &task, "add").await;
    resume_and_apply_bulk(&env, &mut lead, &task, "add", next).await;
    assert_eq!(member_triage(&env, &task).await.as_deref(), Some(TRIAGE_A));
}

#[checklist_test_pg::pg_test]
async fn cl_796_reenrolled_orchestrator_bulk_remove_points_at_resume_then_applies() {
    let env = Pass31Env::new().await;
    let (key, machine, binding, mut lead, task) = setup_orchestrated_bulk(&env).await;
    let rev = triage_revision(&env).await;
    let add = json!({"project_id": PROJECT, "group_id": TRIAGE_A, "task_id": task,
        "expected_revision": rev, "action": "add"});
    env.ok(&mut lead, "group_membership", add).await;
    assert_eq!(member_triage(&env, &task).await.as_deref(), Some(TRIAGE_A));

    let reenrolled = env.fixture.agent(&key, &machine, &binding).await;
    let mut lead = env.mcp(&reenrolled);
    let next = assert_bulk_recovery_refused(&env, &mut lead, &task, "remove").await;
    assert_eq!(member_triage(&env, &task).await.as_deref(), Some(TRIAGE_A));
    resume_and_apply_bulk(&env, &mut lead, &task, "remove", next).await;
    assert_eq!(member_triage(&env, &task).await, None);
}

async fn setup_orchestrated_bulk(
    env: &Pass31Env,
) -> (Key, Credentials, BrokerBinding, Mcp, String) {
    let (key, machine, binding) = bulk_machine(env).await;
    let mut lead = env.mcp(&env.fixture.agent(&key, &machine, &binding).await);
    start_orchestration(env, &mut lead).await;
    let task = loose_ticket(env, &mut lead).await;
    (key, machine, binding, lead, task)
}

#[checklist_test_pg::pg_test]
async fn cl_796_bulk_undo_of_add_refuses_on_orchestrated_triage() {
    let env = Pass31Env::new().await;
    let (key, machine, binding) = bulk_machine(&env).await;
    let other_binding = BrokerBinding {
        conversation: "cl796-bulk-other".into(),
        ..binding.clone()
    };
    let mut lead = env.mcp(&env.fixture.agent(&key, &machine, &binding).await);
    let mut other = env.mcp(&env.fixture.agent(&key, &machine, &other_binding).await);
    let task = loose_ticket(&env, &mut other).await;

    let preview = bulk(&env, &mut other, &task, "add", true).await;
    assert_eq!(preview["data"]["rows"][0]["eligible"], true, "{preview}");
    let applied = bulk_apply(&env, &mut other, &task, "add", &preview["data"]["rows"][0]).await;
    assert_ne!(applied["isError"], true, "{applied}");
    let original_id = applied["structuredContent"]["data"]["command_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(member_triage(&env, &task).await.as_deref(), Some(TRIAGE_A));

    start_orchestration(&env, &mut lead).await;
    let rev_before = ticket_revision(&env, &task).await;
    let undo_preview = env
        .ok(
            &mut other,
            "task_bulk_undo",
            undo_args(&original_id, &task, rev_before, true),
        )
        .await;
    assert_eq!(
        undo_preview["data"]["rows"][0]["eligible"], false,
        "{undo_preview}"
    );
    assert_eq!(
        undo_preview["data"]["rows"][0]["code"], "TRIAGE_ORCHESTRATED",
        "{undo_preview}"
    );
    let undo_refused = env
        .call(
            &mut other,
            "task_bulk_undo",
            undo_args(&original_id, &task, rev_before, false),
        )
        .await;
    assert_eq!(undo_refused["isError"], true, "{undo_refused}");
    let body = &undo_refused["structuredContent"];
    assert_eq!(body["error"]["code"], "BULK_CONFLICT", "{body}");
    assert_eq!(
        body["error"]["details"]["rows"][0]["code"], "TRIAGE_ORCHESTRATED",
        "{body}"
    );
    assert_eq!(member_triage(&env, &task).await.as_deref(), Some(TRIAGE_A));
    assert_eq!(ticket_revision(&env, &task).await, rev_before);
}

async fn start_orchestration(env: &Pass31Env, lead: &mut Mcp) {
    let rev = triage_revision(env).await;
    let start = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start",
        "expected_revision": rev});
    env.ok(lead, "triage_orchestrate", start).await;
}

async fn assert_bulk_recovery_refused(
    env: &Pass31Env,
    lead: &mut Mcp,
    task: &str,
    action: &str,
) -> Value {
    let revision = triage_revision(env).await;
    let resume = json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "expected_revision": revision,
        "action": "resume", "reason": "Resume the same verified native conversation"});
    let preview = bulk(env, lead, task, action, true).await;
    assert_recovery_row(&preview["data"]["rows"][0], &resume);

    let refused = bulk_apply(env, lead, task, action, &preview["data"]["rows"][0]).await;
    assert_eq!(refused["isError"], true, "{refused}");
    let refused = &refused["structuredContent"];
    assert_eq!(refused["error"]["code"], "BULK_CONFLICT", "{refused}");
    assert_recovery_row(&refused["error"]["details"]["rows"][0], &resume);
    let next = &refused["recovery"]["next_action"];
    assert_eq!(next["tool"], "triage_orchestrate", "{refused}");
    assert_eq!(next["arguments"], resume, "{refused}");
    assert_eq!(
        triage_revision(env).await,
        revision,
        "refusals change nothing"
    );
    next["arguments"].clone()
}

async fn resume_and_apply_bulk(
    env: &Pass31Env,
    lead: &mut Mcp,
    task: &str,
    action: &str,
    resume_args: Value,
) {
    let resumed = env.ok(lead, "triage_orchestrate", resume_args).await;
    assert_eq!(
        resumed["data"]["orchestration_connection"], "current",
        "{resumed}"
    );
    let preview = bulk(env, lead, task, action, true).await;
    assert_eq!(preview["data"]["rows"][0]["eligible"], true, "{preview}");
    let applied = bulk_apply(env, lead, task, action, &preview["data"]["rows"][0]).await;
    assert_ne!(applied["isError"], true, "{applied}");
}

/// A Codex container machine whose orchestrator may also run `task_bulk_edit` and `task_bulk_undo`
/// (the shared pass31 workers are not granted them).
async fn bulk_machine(env: &Pass31Env) -> (Key, Credentials, BrokerBinding) {
    let capabilities = ALL_CAPS
        .iter()
        .chain(&["task_bulk_edit", "task_bulk_undo"])
        .map(|s| (*s).to_owned());
    let binding = BrokerBinding {
        binding_scope: "codex_container".into(),
        conversation: "cl779-bulk-lead".into(),
        ..container_binding("bulk", capabilities)
    };
    enroll_container_machine(env, binding).await
}

/// The refused row keeps its code plus the ready resume of a single membership change.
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

async fn bulk(env: &Pass31Env, mcp: &mut Mcp, task: &str, action: &str, preview: bool) -> Value {
    let tasks = json!([{"task_id": task, "expected_revision": ticket_revision(env, task).await}]);
    env.ok(mcp, "task_bulk_edit", bulk_args(tasks, action, preview))
        .await
}

async fn bulk_apply(
    env: &Pass31Env,
    mcp: &mut Mcp,
    task: &str,
    action: &str,
    preview_row: &Value,
) -> Value {
    let tasks = json!([{"task_id": task, "expected_revision": ticket_revision(env, task).await,
        "expected_membership": preview_row["current_membership"]}]);
    env.call(mcp, "task_bulk_edit", bulk_args(tasks, action, false))
        .await
}

fn bulk_args(tasks: Value, action: &str, preview: bool) -> Value {
    json!({"project_id": PROJECT, "tasks": tasks, "preview": preview,
        "changes": {"kind": "triage", "triage_id": TRIAGE_A, "action": action}})
}

fn undo_args(original_command_id: &str, task: &str, revision: i64, preview: bool) -> Value {
    json!({"project_id": PROJECT, "original_command_id": original_command_id, "preview": preview,
        "tasks": [{"task_id": task, "expected_revision": revision}]})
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
