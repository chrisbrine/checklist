#[path = "pg_global_check_tests.rs"]
mod pg_global_check_tests;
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

const WAKE_BUDGET: Duration = Duration::from_millis(50);

#[tokio::test]
async fn pg_operation_wait_wakes_within_50ms_and_reads_receipts_in_one_tx() {
    let Some(fx) = PgFixture::open().await else {
        return;
    };
    let agent = "cl669-agent-1";
    let token = fx
        .seed_agent(agent, &["task_bulk_edit", "message_send"])
        .await;
    sqlx::query("ANALYZE").execute(&fx.pool).await.unwrap();
    assert_direct_single_tx(&fx, &token).await;
    assert_fast_success_wake(&fx, agent, &token).await;
    assert_fast_failure_wake(&fx, agent, &token).await;
    assert_changes_wake_advances_cache(&fx, &token).await;
    assert_payload_and_message_single_tx(&fx, &token).await;
}

async fn assert_direct_single_tx(fx: &PgFixture, token: &str) {
    let (_, op_id) = fx.enqueue_agent_op(token, "task_bulk_edit").await;
    // Warm PostgreSQL's generic plan cache (plan_cache_mode=auto switches on
    // execution 6) while proving each read_bound_receipt runs in 1 tx.
    for _ in 0..6 {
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
}

async fn assert_fast_success_wake(fx: &PgFixture, agent: &str, token: &str) {
    let ((receipt, _, finished, _), proof, latency, post_wake_tx) = complete_while_waiting(
        fx,
        agent,
        token,
        Terminal::Success(ReceiptBody::Inline(json!({"ok": true}))),
    )
    .await;
    assert!(proof.is_some());
    assert_eq!(finished, Some(true));
    eprintln!(
        "cl669_pg_success_wake: latency_ms={:.2} post_wake_tx={post_wake_tx}",
        latency.as_secs_f64() * 1000.0,
    );
    assert!(
        latency < WAKE_BUDGET,
        "PG wake latency {latency:?} exceeded {WAKE_BUDGET:?} wake budget"
    );
    assert_eq!(post_wake_tx, 1, "post-wake re-check must run in 1 tx");
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Operation(op) if matches!(op.state, OperationState::Succeeded(_))
    ));
}

async fn assert_fast_failure_wake(fx: &PgFixture, agent: &str, token: &str) {
    let ((receipt, _, done, _), _, latency, post_wake_tx) = complete_while_waiting(
        fx,
        agent,
        token,
        Terminal::Failure {
            code: "CONFLICT".into(),
            body: None,
        },
    )
    .await;
    eprintln!(
        "cl669_pg_failure_wake: latency_ms={:.2} post_wake_tx={post_wake_tx}",
        latency.as_secs_f64() * 1000.0
    );
    assert!(
        latency < WAKE_BUDGET,
        "failure wake latency {latency:?} exceeded {WAKE_BUDGET:?} wake budget"
    );
    assert_eq!(
        post_wake_tx, 1,
        "post-wake failure re-check must run in 1 tx"
    );
    assert_eq!(done, Some(true));
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Operation(op) if matches!(op.state, OperationState::Failed(_))
    ));
}

async fn complete_while_waiting(
    fx: &PgFixture,
    agent: &str,
    token: &str,
    terminal: Terminal,
) -> (WaitedReceipt, Option<StreamAuthority>, Duration, u64) {
    let (_, op_id) = fx.enqueue_agent_op(token, "task_bulk_edit").await;
    let wait_before = fx.tx_count();
    let waiter = fx.spawn_wait(token, op_id, Duration::from_secs(10));
    fx.wait_until_parked(wait_before + 2).await;
    assert_eq!(
        fx.tx_count() - wait_before,
        2,
        "1 read tx + 1 one-time cover tx"
    );
    let before_wake = fx.tx_count();
    fx.complete_op(agent, op_id, terminal).await;
    let committed_at = StdInstant::now();
    let (reply, proof) = timeout(Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();
    let latency = committed_at.elapsed();
    let post_wake_tx = fx.tx_count() - before_wake;
    (reply.unwrap(), proof, latency, post_wake_tx)
}

async fn assert_changes_wake_advances_cache(fx: &PgFixture, token: &str) {
    let (cmd_id, op_id) = fx.enqueue_agent_op(token, "task_bulk_edit").await;
    let wait_before = fx.tx_count();
    let waiter = fx.spawn_wait(token, op_id, Duration::from_secs(10));
    fx.wait_until_parked(wait_before + 2).await;
    let before_wake = fx.tx_count();
    let advances_before = fx.cache_advance_count();
    complete_via_changes_notify(fx, &cmd_id, op_id).await;
    let notified_at = StdInstant::now();
    let (reply, _) = timeout(Duration::from_secs(2), waiter)
        .await
        .unwrap()
        .unwrap();
    let latency = notified_at.elapsed();
    let (receipt, _, finished, _) = reply.unwrap();
    eprintln!(
        "cl669_pg_changes_wake: latency_ms={:.2} post_wake_tx={} cache_advances={}",
        latency.as_secs_f64() * 1000.0,
        fx.tx_count() - before_wake,
        fx.cache_advance_count() - advances_before,
    );
    assert_eq!(finished, Some(true));
    assert_eq!(
        fx.cache_advance_count(),
        advances_before,
        "Wake::Changes must wake operation_wait directly without advance_cache DB churn"
    );
    assert!(
        latency < WAKE_BUDGET,
        "changes wake latency {latency:?} exceeded {WAKE_BUDGET:?} wake budget"
    );
    assert_eq!(
        fx.tx_count() - before_wake,
        1,
        "post-wake changes re-check must run in 1 tx"
    );
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Operation(op) if matches!(op.state, OperationState::Succeeded(_))
    ));
}

async fn complete_via_changes_notify(fx: &PgFixture, cmd_id: &str, op_id: Uuid) {
    let mut tx = fx.pool.begin().await.unwrap();
    sqlx::query(
        "UPDATE checklist.commands
         SET state='succeeded',result='{\"ok\":true}'::jsonb,
             terminal_at=clock_timestamp(),semantic_committed=true
         WHERE command_id=$1",
    )
    .bind(cmd_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.operations
         SET state='succeeded',revision=revision+1,terminal_at=clock_timestamp()
         WHERE id=$1",
    )
    .bind(op_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query("SELECT pg_notify('checklist_changes','')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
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

#[tokio::test]
async fn pg_native_capture_receipt_uses_registration_authority() {
    use checklist_api::source_capture;
    use checklist_store_admission::{CommandOutcome, TransactionWork};

    let Some(fx) = PgFixture::open().await else {
        return;
    };
    let token = fx.seed_agent("capture-holder", &["work_submit"]).await;
    let other = fx.seed_agent("other-worker", &["work_submit"]).await;
    let id = Uuid::new_v4();
    let body = json!({
        "capture_id": id, "sha256": "ab".repeat(32), "archive_attachment_id": id,
        "archive_object_version": 1, "archive_sha256": "cd".repeat(32)
    });
    let data = body.clone();
    let (cmd, _) = fx
        .submit_action(&token, source_capture::ACTION, async move |_| {
            let result = Terminal::Success(ReceiptBody::Inline(data.clone()));
            Ok(TransactionWork::new(CommandOutcome::Complete(result)))
        })
        .await;
    let locator = ReceiptLocator::Command(cmd.to_string().parse().unwrap());
    let read = async |who: &str, project: &str| {
        fx.registry
            .await_receipt(who, locator, Some(project), None, None)
            .await
    };
    let (result, authority) = read(&token, PROJECT).await;
    let (receipt, _, _, _) = result.unwrap();
    assert!(authority.is_some());
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(v))) if v == body
    ));
    for (who, project) in [(&other, PROJECT), (&token, "other-project")] {
        assert!(matches!(
            read(who, project).await.0,
            Err(AuthError::Store(Error::NotFound | Error::Unauthorized))
        ));
    }
}
