//! Live PG 19 regression tests for CL-938 Bug C: authorized agents can poll their own
//! store-scoped (`project_id IS NULL`) `integration_check_start` operation to terminal state,
//! while other agents, non-integration store operations, and unauthorized agents remain refused.

use checklist_api_integrations::auth::worker_action;
use checklist_domain::identity::Permission;
use checklist_store_admission::{OperationState, ReceiptOutcome};
use checklist_store_core::{AuthError, Error};
use checklist_store_integrations::CheckRunCounts;
use checklist_store_runtime::identity::{AgentAction, BoundReceiptQuery, ReceiptLocator};
use serde_json::json;
use uuid::Uuid;

use super::fixture::TestHarness;

fn integration_actions(method: &str) -> Vec<AgentAction> {
    match method {
        "integration_check_start" => {
            vec![worker_action("integration_check_start", Permission::Write)]
        }
        "backup_create" => vec![worker_action("backup_create", Permission::Write)],
        _ => Vec::new(),
    }
}

async fn insert_store_op(h: &TestHarness, principal: &str, method: &str) -> Uuid {
    let op_id = Uuid::new_v4();
    let cmd_id = Uuid::new_v4().to_string();
    let inc = h.service.store.identity().incarnation;
    sqlx::query(
        "INSERT INTO checklist.commands (
             principal, command_id, project_id, method, digest, incarnation,
             admitted_at, replay_until, state, receipt_kind, semantic_committed
         ) VALUES (
             $1, $2, NULL, $3, decode(repeat('ab', 32), 'hex'), $4,
             clock_timestamp(), clock_timestamp() + interval '1 hour',
             'accepted', 'command', false
         )",
    )
    .bind(principal)
    .bind(&cmd_id)
    .bind(method)
    .bind(inc)
    .execute(&h.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.operations (
             id, project_id, principal, command_id, method, intent_digest, incarnation,
             grant_generation, removal_scope, revision, state, recoverable,
             created_at, started_at, intent
         ) VALUES (
             $1, NULL, $2, $3, $4, decode(repeat('ab', 32), 'hex'), $5,
             1, 'store', 1, 'queued', false, clock_timestamp(), NULL, '{}'::jsonb
         )",
    )
    .bind(op_id)
    .bind(principal)
    .bind(&cmd_id)
    .bind(method)
    .bind(inc)
    .execute(&h.pool)
    .await
    .unwrap();
    op_id
}

async fn poll_global_op(
    h: &TestHarness,
    token: &str,
    op_id: Uuid,
    project_hint: Option<&str>,
) -> Result<checklist_store_admission::BoundReceiptRead, AuthError> {
    let read = h
        .service
        .identity
        .read_bound_receipt(
            BoundReceiptQuery {
                access: token,
                locator: ReceiptLocator::Operation(op_id),
                project_hint,
            },
            integration_actions,
            || {},
        )
        .await
        .map_err(|failure| failure.error)?;
    let actions = integration_actions(&read.address.method);
    h.service
        .identity
        .receipt_response_coverage(token, &read.address, Some(&actions))
        .await?;
    Ok(read)
}

#[checklist_test_pg::integration_test]
async fn agent_can_poll_own_global_check_operation_while_others_and_store_ops_stay_refused() {
    let h = TestHarness::open().await;
    h.set_project_rule_changes("proj-a", "allowed").await;

    // 1. Authorized agent (agent_rule_changes=allowed) starts global check -> 202 + op_id.
    let (st, started) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_check_start",
            json!({ "scope": "global" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 202, "global check start failed: {started}");
    let op_id = Uuid::parse_str(started["operation_id"].as_str().unwrap()).unwrap();
    let run_id = started["data"]["run_id"].as_str().unwrap().to_owned();

    // 2. Owning agent polls queued global operation and passes response coverage without 403.
    let queued = poll_global_op(&h, &h.agent_a_token, op_id, None)
        .await
        .expect("owning agent must poll own global check op");
    assert_eq!(queued.address.method, "integration_check_start");
    assert!(queued.address.project.is_none());
    assert!(matches!(
        queued.receipt.outcome,
        ReceiptOutcome::Operation(ref op) if op.id == op_id && matches!(op.state, OperationState::Queued)
    ));

    // 3. Complete run and confirm owning agent polls terminal succeeded receipt cleanly.
    let counts = CheckRunCounts {
        new: 0,
        skipped: 2,
        carried_over: 0,
        failed: 0,
    };
    h.service
        .store
        .integrations()
        .finish_check_run(&run_id, true, counts, &[])
        .await
        .unwrap();
    let done = poll_global_op(&h, &h.agent_a_token, op_id, None)
        .await
        .expect("owning agent must poll terminal global check op");
    assert!(matches!(
        done.receipt.outcome,
        ReceiptOutcome::Operation(ref op) if op.id == op_id && matches!(op.state, OperationState::Succeeded(_))
    ));

    // 4. Negative controls: wrong principal, wrong project_hint, non-integration store op, and revoked rule changes.
    assert_negative_controls(&h, op_id).await;
    h.teardown().await;
}

async fn assert_negative_controls(h: &TestHarness, agent_a_op: Uuid) {
    assert_foreign_and_store_refusals(h, agent_a_op).await;
    assert_rule_revocation_and_orchestrator(h, agent_a_op).await;
}

async fn assert_poll_err(
    h: &TestHarness,
    token: &str,
    op_id: Uuid,
    hint: Option<&str>,
    expected_unauthorized: bool,
) {
    let err = poll_global_op(h, token, op_id, hint).await.err().unwrap();
    if expected_unauthorized {
        assert!(matches!(err, AuthError::Store(Error::Unauthorized)));
    } else {
        assert!(matches!(err, AuthError::Store(Error::NotFound)));
    }
}

async fn assert_foreign_and_store_refusals(h: &TestHarness, agent_a_op: Uuid) {
    // Another agent principal polling agent_a's global op -> 404 NotFound.
    assert_poll_err(h, &h.orch_token, agent_a_op, None, false).await;
    // Bogus project_hint on a global (project_id IS NULL) op -> 404 NotFound.
    assert_poll_err(h, &h.agent_a_token, agent_a_op, Some("proj-a"), false).await;
    // Non-integration store-scoped operation owned by agent_a -> 403 Unauthorized.
    let backup_op = insert_store_op(h, "agent-a", "backup_create").await;
    assert_poll_err(h, &h.agent_a_token, backup_op, None, true).await;
    // Owner's global check operation polled by agent_a -> 404 NotFound.
    let owner_op = insert_store_op(h, "owner:chris", "integration_check_start").await;
    assert_poll_err(h, &h.agent_a_token, owner_op, None, false).await;
}

async fn assert_rule_revocation_and_orchestrator(h: &TestHarness, agent_a_op: Uuid) {
    // Switching proj-a to owner_only denies non-orchestrator agent_a (403) while orchestrator still succeeds.
    h.set_project_rule_changes("proj-a", "owner_only").await;
    assert_poll_err(h, &h.agent_a_token, agent_a_op, None, true).await;

    let (st, orch_start) = h
        .call_mcp(
            &h.orch_token,
            "integration_check_start",
            json!({ "scope": "global" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 202);
    let orch_op = Uuid::parse_str(orch_start["operation_id"].as_str().unwrap()).unwrap();
    let orch_read = poll_global_op(h, &h.orch_token, orch_op, None)
        .await
        .expect("designated orchestrator polls own global check op even under owner_only");
    assert_eq!(orch_read.address.method, "integration_check_start");
}
