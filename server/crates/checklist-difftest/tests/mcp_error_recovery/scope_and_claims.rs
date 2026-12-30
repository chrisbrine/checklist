//! Missing scope, mismatched revision, and conflicting claim recovery tests (CL-636).

use crate::suite_mcp_error_recovery::harness::{
    FOREIGN_TASK, RecoveryEnv, TASK, assert_no_leaks, assert_recovery, assert_server_text_synced,
};
use crate::suite_mcp_error_recovery::identity_fixture::{OTHER_PROJECT, PROJECT};
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn missing_scope_and_auth_denial_omit_inaccessible_ids_and_cannot_broaden_authority() {
    let env = RecoveryEnv::new().await;
    let mut worker = env.mcp_client(&env.worker_a);
    check_missing_and_malformed_scope(&env, &mut worker).await;
    check_foreign_scope_and_not_found(&env, &mut worker).await;
    check_observer_cannot_escalate(&env).await;
}

async fn check_missing_and_malformed_scope(env: &RecoveryEnv, worker: &mut Mcp) {
    let missing = env.call(worker, "task_list", json!({})).await;
    assert_eq!(missing["isError"], true);
    assert_server_text_synced(&missing);
    let data = &missing["structuredContent"];
    assert_recovery(
        data,
        "INVALID_INPUT",
        "rejected_before_execution",
        "new_intent_after_change",
        "project_resolve",
    );
    assert_eq!(data["recovery"]["affected"]["field"], "project_id");
    assert_eq!(data["recovery"]["affected"]["resource"], "project");

    let secret = "secret-bad-scope-token";
    let bad = json!({
        "project_id": format!("bad\n{secret}"), "task_id": TASK,
        "expected_revision": 1, "patch": {"title": "x"}
    });
    let malformed = env.call(worker, "task_edit", bad).await;
    assert_eq!(malformed["isError"], true);
    assert_recovery(
        &malformed["structuredContent"],
        "INVALID_INPUT",
        "rejected_before_execution",
        "new_intent_after_change",
        "project_resolve",
    );
    assert_no_leaks(&malformed, &[secret, &env.worker_a.access_token]);
}

async fn check_foreign_scope_and_not_found(env: &RecoveryEnv, worker: &mut Mcp) {
    let foreign = env
        .call(worker, "task_list", json!({"project_id": OTHER_PROJECT}))
        .await;
    assert_eq!(foreign["isError"], true);
    let fd = &foreign["structuredContent"];
    assert_recovery(
        fd,
        "FORBIDDEN",
        "rejected_before_execution",
        "do_not_retry",
        "project_list",
    );
    assert_eq!(fd["recovery"]["retry"]["retryable"], false);
    assert_no_leaks(
        &foreign,
        &[OTHER_PROJECT, FOREIGN_TASK, &env.worker_a.access_token],
    );

    let next = &fd["recovery"]["next_action"];
    let projects = env
        .call(
            worker,
            next["tool"].as_str().unwrap(),
            next["arguments"].clone(),
        )
        .await;
    assert_eq!(projects["isError"], false);
    assert_no_leaks(&projects, &[OTHER_PROJECT, FOREIGN_TASK]);

    let missing = env
        .call(
            worker,
            "task_context",
            json!({"project_id": PROJECT, "task_id": FOREIGN_TASK}),
        )
        .await;
    assert_recovery(
        &missing["structuredContent"],
        "NOT_FOUND",
        "rejected_before_execution",
        "new_intent_after_change",
        "task_list",
    );
    assert_no_leaks(&missing, &[FOREIGN_TASK]);
}

async fn check_observer_cannot_escalate(env: &RecoveryEnv) {
    let mut observer = env.mcp_client(&env.observer);
    let edit = json!({
        "project_id": PROJECT, "task_id": TASK,
        "expected_revision": 1, "patch": {"title": "Escalated"}
    });
    let denied = env.call(&mut observer, "task_edit", edit).await;
    assert_recovery(
        &denied["structuredContent"],
        "FORBIDDEN",
        "rejected_before_execution",
        "do_not_retry",
        "project_list",
    );
    assert_eq!(env.ticket_revision(TASK).await, 1);
    assert_eq!(env.command_count("task_edit").await, 0);
}

#[checklist_test_pg::pg_test]
async fn mismatched_revision_exposes_current_revision_and_prevents_mutated_replay() {
    let env = RecoveryEnv::new().await;
    let mut worker = env.mcp_client(&env.worker_a);
    let ok = edit_task(&env, &mut worker, 1, "Rev 2").await;
    assert_eq!(ok["isError"], false, "{ok}");
    assert_eq!(ok["structuredContent"]["write_outcome"], "applied");
    assert_eq!(env.ticket_revision(TASK).await, 2);

    let (stale_cmd, proof) = env.mint_admission(&env.worker_a).await;
    let conflict = env
        .direct_edit(&stale_cmd, &proof, 1, "Stale attempt")
        .await;
    assert_revision_conflict(&env, &mut worker, &conflict, &proof).await;
    assert_mutated_replay_rejected(&env, &stale_cmd, &proof).await;

    let updated = edit_task(&env, &mut worker, 2, "Rev 3").await;
    assert_eq!(updated["isError"], false, "{updated}");
    assert_eq!(updated["structuredContent"]["write_outcome"], "applied");
    assert_eq!(env.ticket_revision(TASK).await, 3);
}

async fn assert_revision_conflict(
    env: &RecoveryEnv,
    worker: &mut Mcp,
    conflict: &Value,
    proof: &str,
) {
    assert_eq!(conflict["isError"], true);
    assert_server_text_synced(conflict);
    let data = &conflict["structuredContent"];
    assert_recovery(
        data,
        "REVISION_CONFLICT",
        "stale_inputs",
        "new_intent_after_change",
        "task_context",
    );
    let rec = &data["recovery"];
    assert_eq!(rec["current_revision"], 2);
    assert_eq!(rec["affected"]["field"], "expected_revision");
    assert_eq!(rec["retry"]["retryable"], true);
    assert_eq!(rec["next_action"]["arguments"]["project_id"], PROJECT);
    assert_eq!(rec["next_action"]["arguments"]["task_id"], TASK);
    assert_no_leaks(conflict, &[proof, &env.worker_a.access_token]);

    let next = &rec["next_action"];
    let ctx = env
        .call(
            worker,
            next["tool"].as_str().unwrap(),
            next["arguments"].clone(),
        )
        .await;
    assert_eq!(ctx["isError"], false, "{ctx}");
    assert_eq!(ctx["structuredContent"]["task"]["revision"], 2);
}

async fn assert_mutated_replay_rejected(env: &RecoveryEnv, stale_cmd: &str, proof: &str) {
    let reused = env
        .direct_edit(stale_cmd, proof, 2, "Reused stale id")
        .await;
    assert_eq!(reused["isError"], true);
    let data = &reused["structuredContent"];
    assert_recovery(
        data,
        "IDEMPOTENCY_CONFLICT",
        "terminal_failure",
        "reconcile_original_intent",
        "command_status",
    );
    assert_eq!(data["recovery"]["retry"]["retryable"], false);
    assert_eq!(env.ticket_revision(TASK).await, 2);
}

async fn edit_task(env: &RecoveryEnv, worker: &mut Mcp, rev: i64, title: &str) -> Value {
    let args = json!({
        "project_id": PROJECT, "task_id": TASK,
        "expected_revision": rev, "patch": {"title": title}
    });
    env.call(worker, "task_edit", args).await
}

#[checklist_test_pg::pg_test]
async fn conflicting_claim_hides_claim_token_and_blocks_authority_escalation() {
    let env = RecoveryEnv::new().await;
    let mut worker_a = env.mcp_client(&env.worker_a);
    let claim_args = json!({"project_id": PROJECT, "task_id": TASK, "expected_revision": 1});
    let claimed = env.call(&mut worker_a, "work_claim", claim_args).await;
    assert_eq!(claimed["isError"], false, "{claimed}");
    assert_eq!(claimed["structuredContent"]["write_outcome"], "applied");
    let token = claimed["structuredContent"]["data"]["claim_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let rev = env.ticket_revision(TASK).await;

    check_peer_claim_conflict(&env, rev, &token).await;
    let takeover_args = check_self_claim_recovery(&env, &mut worker_a, rev, &token).await;
    check_observer_takeover_denied(&env, takeover_args, rev).await;
}

async fn check_peer_claim_conflict(env: &RecoveryEnv, rev: i64, token: &str) {
    let mut worker_b = env.mcp_client(&env.worker_b);
    let args = json!({"project_id": PROJECT, "task_id": TASK, "expected_revision": rev});
    let conflict = env.call(&mut worker_b, "work_claim", args).await;
    assert_eq!(conflict["isError"], true);
    assert_server_text_synced(&conflict);
    let data = &conflict["structuredContent"];
    assert_recovery(
        data,
        "CLAIM_CONFLICT",
        "stale_inputs",
        "new_intent_after_change",
        "task_context",
    );
    assert_eq!(data["recovery"]["affected"]["resource"], "claim");
    assert_eq!(data["recovery"]["next_action"]["kind"], "read");
    assert_no_leaks(&conflict, &[token, &env.worker_a.access_token]);
    assert_eq!(env.attempt_count(TASK).await, 1);
}

async fn check_self_claim_recovery(
    env: &RecoveryEnv,
    worker_a: &mut Mcp,
    rev: i64,
    token: &str,
) -> Value {
    let args = json!({"project_id": PROJECT, "task_id": TASK, "expected_revision": rev});
    let retry = env.call(worker_a, "work_claim", args).await;
    assert_eq!(retry["isError"], true);
    let data = &retry["structuredContent"];
    assert_recovery(
        data,
        "CLAIM_RECOVERY_REQUIRED",
        "stale_inputs",
        "new_intent_after_change",
        "work_takeover",
    );
    assert_eq!(data["recovery"]["next_action"]["kind"], "command");
    assert_eq!(
        data["recovery"]["next_action"]["arguments"]["project_id"],
        PROJECT
    );
    assert_eq!(
        data["recovery"]["next_action"]["arguments"]["task_id"],
        TASK
    );
    assert_no_leaks(&retry, &[token]);
    data["recovery"]["next_action"]["arguments"].clone()
}

async fn check_observer_takeover_denied(env: &RecoveryEnv, mut args: Value, rev: i64) {
    let mut observer = env.mcp_client(&env.observer);
    args["expected_revision"] = json!(rev);
    args["reason"] = json!("attempted escalation");
    let refused = env.call(&mut observer, "work_takeover", args).await;
    assert_eq!(refused["isError"], true);
    assert_recovery(
        &refused["structuredContent"],
        "FORBIDDEN",
        "rejected_before_execution",
        "do_not_retry",
        "project_list",
    );
    assert_eq!(env.attempt_count(TASK).await, 1);
}
