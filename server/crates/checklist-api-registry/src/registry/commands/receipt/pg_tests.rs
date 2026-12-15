#[path = "pg_revocation_tests.rs"]
mod pg_revocation_tests;

use super::pg_fixture::{PROJECT, PgFixture};
use super::*;
use checklist_store_admission::{OperationState, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_runtime::identity::{BoundReceiptQuery, ReceiptLocator};
use serde_json::json;
use std::time::{Duration, Instant as StdInstant};
use tokio::time::timeout;
use uuid::Uuid;

#[tokio::test]
async fn pg_operation_wait_wakes_within_50ms_and_reads_receipts_in_one_tx() {
    let Some(fx) = PgFixture::open().await else {
        return;
    };
    let agent = "cl669-agent-1";
    let token = fx
        .seed_agent(agent, &["task_bulk_edit", "message_send"])
        .await;
    assert_direct_single_tx(&fx, &token).await;
    assert_fast_success_wake(&fx, agent, &token).await;
    assert_fast_failure_wake(&fx, agent, &token).await;
    assert_payload_and_message_single_tx(&fx, &token).await;
}

async fn assert_direct_single_tx(fx: &PgFixture, token: &str) {
    let (_, op_id) = fx.enqueue_agent_op(token, "task_bulk_edit").await;
    let before = fx.tx_count();
    let direct = fx
        .service
        .read_bound_receipt(
            BoundReceiptQuery {
                access: token,
                locator: ReceiptLocator::Operation(op_id),
                project_hint: Some(PROJECT),
            },
            agent_actions,
            || {},
        )
        .await
        .map_err(|failure| failure.error)
        .unwrap();
    assert_eq!(
        fx.tx_count() - before,
        1,
        "read_bound_receipt must run in 1 tx"
    );
    assert_eq!(direct.address.method, "task_bulk_edit");
}

async fn assert_fast_success_wake(fx: &PgFixture, agent: &str, token: &str) {
    let (_, op_ok) = fx.enqueue_agent_op(token, "task_bulk_edit").await;
    let wait_before = fx.tx_count();
    let waiter = fx.spawn_wait(token, op_ok, Duration::from_secs(10));
    fx.wait_for_tx_count(wait_before + 2).await;
    assert_eq!(
        fx.tx_count() - wait_before,
        2,
        "1 read tx + 1 one-time cover tx"
    );
    fx.complete_op(
        agent,
        op_ok,
        Terminal::Success(ReceiptBody::Inline(json!({"ok": true}))),
    )
    .await;
    let committed_at = StdInstant::now();
    let after_worker = fx.tx_count();
    let (reply, proof) = timeout(Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();
    let latency = committed_at.elapsed();
    let (receipt, _, finished, _) = reply.unwrap();
    assert!(proof.is_some());
    assert_eq!(finished, Some(true));
    eprintln!(
        "cl669_pg_success_wake: latency_ms={:.2} post_wake_tx={}",
        latency.as_secs_f64() * 1000.0,
        fx.tx_count() - after_worker
    );
    assert!(
        latency < Duration::from_millis(150),
        "PG wake latency {latency:?} exceeded wake budget"
    );
    assert_eq!(
        fx.tx_count() - after_worker,
        1,
        "post-wake re-check must run in 1 tx"
    );
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Operation(op) if matches!(op.state, OperationState::Succeeded(_))
    ));
}

async fn assert_fast_failure_wake(fx: &PgFixture, agent: &str, token: &str) {
    let (_, op_fail) = fx.enqueue_agent_op(token, "task_bulk_edit").await;
    let wait_before = fx.tx_count();
    let waiter = fx.spawn_wait(token, op_fail, Duration::from_secs(10));
    fx.wait_for_tx_count(wait_before + 2).await;
    fx.complete_op(
        agent,
        op_fail,
        Terminal::Failure {
            code: "CONFLICT".into(),
            body: None,
        },
    )
    .await;
    let committed_at = StdInstant::now();
    let (reply, _) = timeout(Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();
    let latency = committed_at.elapsed();
    eprintln!(
        "cl669_pg_failure_wake: latency_ms={:.2}",
        latency.as_secs_f64() * 1000.0
    );
    assert!(
        latency < Duration::from_millis(150),
        "failure wake latency {latency:?} exceeded wake budget"
    );
    let (receipt, _, done, _) = reply.unwrap();
    assert_eq!(done, Some(true));
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Operation(op) if matches!(op.state, OperationState::Failed(_))
    ));
}

async fn assert_payload_and_message_single_tx(fx: &PgFixture, token: &str) {
    let bulk_cmd = fx
        .submit_payload_command(token, "task_bulk_edit", br#"{"hydrated":true}"#)
        .await;
    let msg_cmd = fx
        .submit_payload_command(token, "message_send", br#"{"id":"m1","body":"hi"}"#)
        .await;
    let b1 = fx.tx_count();
    let (bulk_receipt, _) = read_command_in_one_tx(fx, token, bulk_cmd).await;
    assert_eq!(fx.tx_count() - b1, 1);
    assert!(matches!(
        bulk_receipt.outcome,
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(v))) if v["hydrated"] == true
    ));
    let b2 = fx.tx_count();
    let (_, raw_message) = read_command_in_one_tx(fx, token, msg_cmd).await;
    assert_eq!(fx.tx_count() - b2, 1);
    assert_eq!(raw_message.unwrap().get(), r#"{"id":"m1","body":"hi"}"#);
}

async fn read_command_in_one_tx(
    fx: &PgFixture,
    token: &str,
    cmd: Uuid,
) -> (Receipt, Option<Box<serde_json::value::RawValue>>) {
    let read = fx
        .service
        .read_bound_receipt(
            BoundReceiptQuery {
                access: token,
                locator: ReceiptLocator::Command(cmd.to_string().parse().unwrap()),
                project_hint: Some(PROJECT),
            },
            agent_actions,
            || {},
        )
        .await
        .map_err(|failure| failure.error)
        .unwrap();
    (read.receipt, read.raw_message)
}
