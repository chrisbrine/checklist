//! Unavailable receipt, reset cursor, and interrupted operation recovery tests (CL-636).

use crate::suite_mcp_error_recovery::harness::{
    RecoveryEnv, TASK, assert_no_leaks, assert_recovery, assert_server_text_synced,
};
use crate::suite_mcp_error_recovery::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use checklist_store_runtime::base::fixture::admission;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn unavailable_receipt_and_dropped_reply_reconcile_without_duplicate_writes() {
    let env = RecoveryEnv::new().await;
    let mut worker = env.mcp_client(&env.worker_a);
    check_temporary_503_receipt(&env, &mut worker).await;
    check_permanent_413_receipt(&env).await;
    check_raw_message_413_receipt(&env).await;
    check_dropped_reply_reconciliation(&env, &mut worker).await;
}

async fn check_temporary_503_receipt(env: &RecoveryEnv, worker: &mut Mcp) {
    let (cmd, proof) = env.mint_admission(&env.worker_a).await;
    env.next_raw_status(503);
    let busy = env
        .direct_edit(&cmd, &proof, 1, "Committed behind 503")
        .await;
    assert_eq!(busy["isError"], true);
    assert_server_text_synced(&busy);
    let bd = &busy["structuredContent"];
    assert_recovery(
        bd,
        "RECEIPT_UNAVAILABLE",
        "unknown",
        "reconcile_original_intent",
        "command_status",
    );
    assert_eq!(bd["error"]["details"]["reason"], "output_busy");
    assert_eq!(bd["recovery"]["retry"]["retryable"], true);
    assert_eq!(
        bd["recovery"]["next_action"]["arguments"]["command_id"],
        cmd
    );
    assert_no_leaks(&busy, &[&proof, &env.worker_a.access_token]);

    let next = &bd["recovery"]["next_action"];
    let status = env
        .call(
            worker,
            next["tool"].as_str().unwrap(),
            next["arguments"].clone(),
        )
        .await;
    assert_eq!(status["isError"], false, "{status}");
    assert_eq!(status["structuredContent"]["write_outcome"], "applied");
    assert_eq!(env.ticket_revision(TASK).await, 2);
    assert_eq!(env.command_count("task_edit").await, 1);
}

async fn check_permanent_413_receipt(env: &RecoveryEnv) {
    let (cmd, proof) = env.mint_admission(&env.worker_a).await;
    env.next_raw_status(413);
    let big = env
        .direct_edit(&cmd, &proof, 2, "Committed behind 413")
        .await;
    assert_eq!(big["isError"], true);
    let data = &big["structuredContent"];
    assert_recovery(
        data,
        "RECEIPT_UNAVAILABLE",
        "applied",
        "do_not_retry",
        "task_context",
    );
    assert_eq!(data["recovery"]["retry"]["retryable"], false);
    assert_eq!(env.ticket_revision(TASK).await, 3);
}

async fn check_raw_message_413_receipt(env: &RecoveryEnv) {
    let (cmd, proof) = env.mint_admission(&env.worker_a).await;
    env.next_raw_status(413);
    let args = json!({
        "command_id": cmd,
        "project_id": PROJECT,
        "task_id": TASK,
        "body": "Committed raw message behind 413"
    });
    let big = env
        .direct_call(
            &env.worker_a,
            "message_send",
            args,
            json!({"checklist/command-admission": proof}),
        )
        .await;
    assert_eq!(big["isError"], true, "{big}");
    assert_server_text_synced(&big);
    assert_recovery(
        &big["structuredContent"],
        "RECEIPT_UNAVAILABLE",
        "applied",
        "do_not_retry",
        "task_list",
    );
    assert_eq!(
        big["structuredContent"]["recovery"]["retry"]["retryable"],
        false
    );
    assert_eq!(env.command_count("message_send").await, 1);

    env.next_raw_status(413);
    let status_big = env
        .direct_call(
            &env.worker_a,
            "command_status",
            json!({"project_id": PROJECT, "command_id": cmd}),
            json!({}),
        )
        .await;
    assert_eq!(status_big["isError"], true, "{status_big}");
    assert_recovery(
        &status_big["structuredContent"],
        "RECEIPT_UNAVAILABLE",
        "applied",
        "do_not_retry",
        "task_list",
    );
    assert_eq!(
        status_big["structuredContent"]["recovery"]["retry"]["retryable"],
        false
    );
}

async fn check_dropped_reply_reconciliation(env: &RecoveryEnv, worker: &mut Mcp) {
    env.drop_next_replies(2);
    let edit = json!({
        "project_id": PROJECT, "task_id": TASK,
        "expected_revision": 3, "patch": {"title": "Dropped reply"}
    });
    let dropped = env.call(worker, "task_edit", edit).await;
    assert_eq!(dropped["isError"], true);
    let dd = &dropped["structuredContent"];
    assert_recovery(
        dd,
        "COMMAND_OUTCOME_UNKNOWN",
        "unknown",
        "reconcile_original_intent",
        "command_status",
    );
    let pending_id = dd["command_id"].as_str().unwrap().to_owned();

    let changed = json!({
        "command_id": pending_id, "project_id": PROJECT, "task_id": TASK,
        "expected_revision": 3, "patch": {"title": "Different body"}
    });
    let mutated = env.call(worker, "task_edit", changed).await;
    assert_eq!(mutated["isError"], true);
    assert_recovery(
        &mutated["structuredContent"],
        "INVALID_INPUT",
        "rejected_before_execution",
        "new_intent_after_change",
        "service_info",
    );

    let reconcile = &dd["recovery"]["next_action"];
    let recovered = env
        .call(
            worker,
            reconcile["tool"].as_str().unwrap(),
            reconcile["arguments"].clone(),
        )
        .await;
    assert_eq!(recovered["isError"], false, "{recovered}");
    assert_eq!(recovered["structuredContent"]["write_outcome"], "applied");
    assert_eq!(env.ticket_revision(TASK).await, 4);
    assert_eq!(env.command_count("task_edit").await, 3);
}

#[checklist_test_pg::pg_test]
async fn reset_cursor_strips_stale_cursor_and_recovers_cleanly() {
    let env = RecoveryEnv::new().await;
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness)
         VALUES($1,'recovery-task-2','ID-2',1,'epic','queued','Second','Brief','work','normal','ready')",
    )
    .bind(PROJECT)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    let mut worker = env.mcp_client(&env.worker_a);

    let first = env
        .call(
            &mut worker,
            "task_list",
            json!({"project_id": PROJECT, "limit": 1}),
        )
        .await;
    assert_eq!(first["isError"], false, "{first}");
    let cursor = first["structuredContent"]["next_cursor"]
        .as_str()
        .unwrap()
        .to_owned();

    let stale_req = json!({"project_id": PROJECT, "limit": 1, "archived": true, "cursor": cursor});
    let reset = env.call(&mut worker, "task_list", stale_req).await;
    assert_eq!(reset["isError"], true);
    assert_server_text_synced(&reset);
    let rd = &reset["structuredContent"];
    assert_recovery(
        rd,
        "CURSOR_RESET",
        "stale_inputs",
        "new_intent_after_change",
        "task_list",
    );
    assert_eq!(rd["recovery"]["affected"]["field"], "cursor");
    assert_eq!(rd["recovery"]["affected"]["resource"], "cursor");
    let next = &rd["recovery"]["next_action"];
    assert_eq!(next["arguments"]["project_id"], PROJECT);
    assert_eq!(next["arguments"]["limit"], 1);
    assert_eq!(next["arguments"]["archived"], true);
    assert!(next["arguments"].get("cursor").is_none());

    let restarted = env
        .call(
            &mut worker,
            next["tool"].as_str().unwrap(),
            next["arguments"].clone(),
        )
        .await;
    assert_eq!(restarted["isError"], false, "{restarted}");
    assert!(
        restarted["structuredContent"]
            .get("write_outcome")
            .is_none()
    );
}

#[checklist_test_pg::pg_test]
async fn interrupted_operation_separates_accepted_queued_running_and_restored_outcomes() {
    let env = RecoveryEnv::new().await;
    let (cmd_id, proof) = env.mint_admission(&env.worker_a).await;
    let op_id = enqueue_preview_operation(&env, &cmd_id, &proof).await;
    assert_queued_interruption(&env, &cmd_id, &op_id).await;
    assert_replay_and_conflict(&env, &cmd_id, &proof, &op_id).await;
    assert_running_interruption(&env, &op_id).await;
    assert_restored_terminal(&env, &op_id).await;
}

async fn enqueue_preview_operation(env: &RecoveryEnv, cmd_id: &str, proof: &str) -> String {
    let args = json!({"command_id": cmd_id, "project_id": PROJECT});
    let accepted = env
        .direct_call(
            &env.worker_a,
            "backup_incomplete_preview",
            args,
            json!({"checklist/command-admission": proof}),
        )
        .await;
    assert_eq!(accepted["isError"], false, "{accepted}");
    assert_server_text_synced(&accepted);
    let ad = &accepted["structuredContent"];
    assert_eq!(ad["command_outcome"], "accepted");
    assert_eq!(ad["write_outcome"], "accepted");
    assert_eq!(ad["recovery"]["code"], "OPERATION_ACCEPTED");
    assert_eq!(
        ad["recovery"]["retry"]["intent_policy"],
        "wait_for_operation"
    );
    assert_eq!(ad["recovery"]["next_action"]["tool"], "operation_wait");
    let op_id = ad["operation_id"].as_str().unwrap().to_owned();
    assert_eq!(
        ad["recovery"]["next_action"]["arguments"]["operation_id"],
        op_id
    );
    assert_eq!(env.operation_count("backup_incomplete_preview").await, 1);
    op_id
}

async fn assert_queued_interruption(env: &RecoveryEnv, cmd_id: &str, op_id: &str) {
    admission(&env.fixture.store)
        .restart_operations()
        .await
        .unwrap();
    let queued = read_operation(env, op_id).await;
    assert_eq!(queued["isError"], true);
    let qd = &queued["structuredContent"];
    assert_recovery(
        qd,
        "OPERATION_INTERRUPTED",
        "rejected_before_execution",
        "reuse_original_intent",
        "command_status",
    );
    assert_eq!(qd["error"]["details"]["recoverable"], true);
    assert_eq!(qd["recovery"]["retry"]["retryable"], true);
    assert_eq!(
        qd["recovery"]["next_action"]["arguments"]["command_id"],
        cmd_id
    );
}

async fn assert_replay_and_conflict(env: &RecoveryEnv, cmd_id: &str, proof: &str, op_id: &str) {
    let same = json!({"command_id": cmd_id, "project_id": PROJECT});
    let readmitted = env
        .direct_call(
            &env.worker_a,
            "backup_incomplete_preview",
            same,
            json!({"checklist/command-admission": proof}),
        )
        .await;
    assert_eq!(readmitted["isError"], false, "{readmitted}");
    assert_eq!(readmitted["structuredContent"]["operation_id"], op_id);
    assert_eq!(readmitted["structuredContent"]["write_outcome"], "accepted");
    assert_eq!(env.operation_count("backup_incomplete_preview").await, 1);

    let mutated = json!({
        "command_id": cmd_id, "project_id": PROJECT, "qualification_name": "cl636-mutated"
    });
    let changed = env
        .direct_call(
            &env.worker_a,
            "backup_create",
            mutated,
            json!({"checklist/command-admission": proof}),
        )
        .await;
    assert_recovery(
        &changed["structuredContent"],
        "IDEMPOTENCY_CONFLICT",
        "terminal_failure",
        "reconcile_original_intent",
        "command_status",
    );
    assert_eq!(env.operation_count("backup_incomplete_preview").await, 1);
    assert_eq!(env.operation_count("backup_create").await, 0);
}

async fn assert_running_interruption(env: &RecoveryEnv, op_id: &str) {
    sqlx::query("UPDATE checklist.operations SET state='running' WHERE id=$1::uuid")
        .bind(op_id)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    admission(&env.fixture.store)
        .restart_operations()
        .await
        .unwrap();
    let running = read_operation(env, op_id).await;
    assert_eq!(running["isError"], true);
    let rd = &running["structuredContent"];
    assert_recovery(
        rd,
        "OPERATION_INTERRUPTED",
        "unknown",
        "reconcile_original_intent",
        "command_status",
    );
    assert_eq!(rd["command_outcome"], "unknown");
}

async fn assert_restored_terminal(env: &RecoveryEnv, op_id: &str) {
    sqlx::query(
        "UPDATE checklist.operations
         SET interruption_code='OPERATION_RESTORED', recoverable=false, outcome_unknown=false
         WHERE id=$1::uuid",
    )
    .bind(op_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();
    let restored = read_operation(env, op_id).await;
    assert_eq!(restored["isError"], true);
    let td = &restored["structuredContent"];
    assert_eq!(td["error"]["code"], "OPERATION_RESTORED");
    assert_eq!(td["write_outcome"], "terminal_failure");
    assert_eq!(td["recovery"]["retry"]["retryable"], false);
    assert_eq!(
        td["recovery"]["retry"]["intent_policy"],
        "new_intent_after_change"
    );
    assert_ne!(td["recovery"]["next_action"]["tool"], "command_status");
}

async fn read_operation(env: &RecoveryEnv, op_id: &str) -> Value {
    env.direct_call(
        &env.worker_a,
        "operation_get",
        json!({"project_id": PROJECT, "operation_id": op_id}),
        json!({}),
    )
    .await
}
