//! Live PG 19 tests for `/v1/operations/{id}` and `/v1/operations/{id}/wait` on
//! agent-owned global (`project_id IS NULL`) `integration_check_start` operations (CL-938 Bug C).

use super::super::pg_fixture::PgFixture;
use checklist_store_admission::{OperationState, ReceiptOutcome};
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::ReceiptLocator;
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

async fn seed_store_operation(fx: &PgFixture, principal: &str, method: &str) -> (String, Uuid) {
    let (op_id, cmd_id) = (Uuid::new_v4(), Uuid::new_v4().to_string());
    let sql = "WITH c AS (
            INSERT INTO checklist.commands (
                principal, command_id, project_id, method, digest, incarnation,
                admitted_at, replay_until, state, receipt_kind, semantic_committed
            ) VALUES (
                $1, $2, NULL, $3, decode(repeat('ef', 32), 'hex'), $4,
                clock_timestamp(), clock_timestamp() + interval '1 hour',
                'accepted', 'command', false
            )
        )
        INSERT INTO checklist.operations (
            id, project_id, principal, command_id, method, intent_digest, incarnation,
            grant_generation, removal_scope, revision, state, recoverable,
            created_at, started_at, intent
        ) VALUES (
            $5, NULL, $1, $2, $3, decode(repeat('ef', 32), 'hex'), $4,
            1, 'store', 1, 'queued', false, clock_timestamp(), NULL, '{}'::jsonb
        )";
    sqlx::query(sql)
        .bind(principal)
        .bind(&cmd_id)
        .bind(method)
        .bind(fx.identity.incarnation)
        .bind(op_id)
        .execute(&fx.pool)
        .await
        .unwrap();
    (cmd_id, op_id)
}

async fn finish_store_operation(fx: &PgFixture, principal: &str, cmd_id: &str, op_id: Uuid) {
    sqlx::query(
        "WITH c AS (
             UPDATE checklist.commands
             SET state='succeeded', result=$2, terminal_at=clock_timestamp(), semantic_committed=true
             WHERE principal=$1 AND command_id=$3
         )
         UPDATE checklist.operations
         SET state='succeeded', revision=revision+1, terminal_at=clock_timestamp()
         WHERE id=$4",
    )
    .bind(principal)
    .bind(json!({"run_id": "run-global-1", "state": "succeeded"}))
    .bind(cmd_id)
    .bind(op_id)
    .execute(&fx.pool)
    .await
    .unwrap();
}

async fn assert_op_denied(fx: &PgFixture, token: &str, op_id: Uuid, expect_unauthorized: bool) {
    let (res, _) = fx
        .registry
        .await_receipt(token, ReceiptLocator::Operation(op_id), None, None, None)
        .await;
    if expect_unauthorized {
        assert!(matches!(res, Err(AuthError::Store(Error::Unauthorized))));
    } else {
        assert!(matches!(res, Err(AuthError::Store(Error::NotFound))));
    }
}

#[tokio::test]
async fn pg_agent_global_integration_check_operation_get_and_wait_succeed_with_least_privilege() {
    let Some(fx) = PgFixture::open().await else {
        return;
    };
    let (owner_agent, other_agent) = ("cl938-agent-a", "cl938-agent-b");
    let token_a = fx
        .seed_agent(owner_agent, &["integration_check_start"])
        .await;
    let token_b = fx
        .seed_agent(other_agent, &["integration_check_start"])
        .await;
    let (cmd_id, op_id) = seed_store_operation(&fx, owner_agent, "integration_check_start").await;
    let (_, backup_op) = seed_store_operation(&fx, owner_agent, "backup_create").await;

    let (res, proof) = fx
        .registry
        .await_receipt(&token_a, ReceiptLocator::Operation(op_id), None, None, None)
        .await;
    assert!(proof.is_some());
    let (receipt, _, _, _) = res.expect("owning agent must read own global check op");
    assert!(matches!(
        receipt.outcome,
        ReceiptOutcome::Operation(op) if op.id == op_id && matches!(op.state, OperationState::Queued)
    ));

    assert_op_denied(&fx, &token_b, op_id, false).await;
    assert_op_denied(&fx, &token_a, backup_op, true).await;

    finish_store_operation(&fx, owner_agent, &cmd_id, op_id).await;
    let (waited, wait_proof) = fx
        .registry
        .await_receipt(
            &token_a,
            ReceiptLocator::Operation(op_id),
            None,
            Some(Duration::from_secs(2)),
            None,
        )
        .await;
    assert!(wait_proof.is_some());
    let (done_receipt, _, finished, _) =
        waited.expect("owning agent operation_wait must return succeeded global check op");
    assert_eq!(finished, Some(true));
    assert!(matches!(
        done_receipt.outcome,
        ReceiptOutcome::Operation(op) if op.id == op_id && matches!(op.state, OperationState::Succeeded(_))
    ));
}
