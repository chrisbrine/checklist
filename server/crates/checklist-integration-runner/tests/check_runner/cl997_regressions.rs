//! CL-997 regression tests for orphaned `running` check reclamation, stale-run schedule
//! unblocking, and unattached `integration_check_start` observer reconciliation.

use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration as StdDuration;

use checklist_integration_core::{
    FakeIssueSource, FakeSourceConfig, IntegrationProviderRegistry, NormalizedExternalState,
};
use checklist_integration_runner::{
    IntegrationRuntime, ScheduledCheckOutcome, maybe_enqueue_scheduled_global_check,
};
use checklist_store_integrations::{
    CheckRunScopeKind, CheckRunState, CheckRunTrigger, StartCheckRunInput,
};
use serde_json::json;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::support::{
    TestHarness,
    probes::ToggleAdmissionGate,
    sources::{mock_item, mock_manifest, mock_scope, valid_token_behavior},
};

#[tokio::test]
async fn orphaned_running_check_reclaimed_and_unattached_observer_reconciled() {
    let (fx, runtime) = start_orphan_runtime().await;
    let (dead_run_id, dead_op) = seed_dead_running_run(&fx).await;
    let unattached_op = seed_unattached_project_op(&fx, "proj-alpha").await;

    runtime.maintenance_tick().await;
    assert_eq!(
        fx.store.get_check_run(&dead_run_id).await.unwrap().state,
        CheckRunState::Failed
    );
    let (op_state, op_code): (String, Option<String>) =
        sqlx::query_as("SELECT state, interruption_code FROM checklist.operations WHERE id = $1")
            .bind(dead_op)
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(
        (op_state.as_str(), op_code.as_deref()),
        ("failed", Some("OPERATION_INTERRUPTED"))
    );
    wait_for_op_succeeded(&fx, unattached_op).await;
    verify_stale_running_unblocks_schedule(&fx).await;
    fx.teardown().await;
}

async fn start_orphan_runtime() -> (TestHarness, IntegrationRuntime) {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_orph".into(), valid_token_behavior("orph-bot"));
    cfg.scopes.push(mock_scope("acme/orph-repo"));
    cfg.items.insert(
        "acme/orph-repo".into(),
        vec![mock_item(
            "acme/orph-repo",
            "7",
            NormalizedExternalState::Open,
            OffsetDateTime::now_utc(),
        )],
    );
    let registry = Arc::new(
        IntegrationProviderRegistry::builder()
            .register_source(Arc::new(FakeIssueSource::new(mock_manifest(), cfg)))
            .unwrap()
            .build(),
    );
    let fx = TestHarness::start(Arc::clone(&registry)).await;
    let conn = fx.create_encrypted_connection("tok_orph", "orph-bot").await;
    fx.create_link(&conn, "proj-alpha", "acme/orph-repo", 25)
        .await;
    let runtime = build_runtime(&fx, registry);
    (fx, runtime)
}

pub(super) fn build_runtime(
    fx: &TestHarness,
    registry: Arc<IntegrationProviderRegistry>,
) -> IntegrationRuntime {
    IntegrationRuntime::from_edge_client(
        Arc::clone(&fx.primary),
        fx.store.clone(),
        Arc::new(AtomicBool::new(false)),
        registry,
        fx.edge_client.clone(),
    )
}

async fn seed_dead_running_run(fx: &TestHarness) -> (String, Uuid) {
    let dead_op = fx.insert_observer_operation("owner:chris", None).await;
    let dead = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Global,
            project_id: None,
            trigger: CheckRunTrigger::Owner,
            triggered_by: "owner:chris".into(),
            observer_operation_id: Some(dead_op),
        })
        .await
        .unwrap();
    fx.store
        .mark_check_run_running(&dead.run.id, 1)
        .await
        .unwrap();
    (dead.run.id, dead_op)
}

async fn verify_stale_running_unblocks_schedule(fx: &TestHarness) {
    let stale_run = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Global,
            project_id: None,
            trigger: CheckRunTrigger::Schedule,
            triggered_by: "service:integration-check".into(),
            observer_operation_id: None,
        })
        .await
        .unwrap()
        .run;
    fx.store
        .mark_check_run_running(&stale_run.id, 1)
        .await
        .unwrap();
    let gate = ToggleAdmissionGate::open();
    let future = OffsetDateTime::now_utc() + Duration::hours(2);
    let outcome = maybe_enqueue_scheduled_global_check(&fx.store, &gate, future)
        .await
        .unwrap();
    assert!(matches!(outcome, ScheduledCheckOutcome::Enqueued(_)));
    assert_eq!(
        fx.store.get_check_run(&stale_run.id).await.unwrap().state,
        CheckRunState::Failed
    );
}

async fn seed_unattached_project_op(fx: &TestHarness, project_id: &str) -> Uuid {
    let op_id = fx
        .insert_observer_operation("agent:crash-recover", Some(project_id))
        .await;
    sqlx::query("UPDATE checklist.operations SET intent = $2 WHERE id = $1")
        .bind(op_id)
        .bind(json!({"scope": "project", "project_id": project_id, "trigger": "agent"}))
        .execute(&fx.pool)
        .await
        .unwrap();
    op_id
}

async fn wait_for_op_succeeded(fx: &TestHarness, op_id: Uuid) {
    for _ in 0..80 {
        let (state, _) = fx.fetch_observer_outcome(op_id).await;
        if state == "succeeded" {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(25)).await;
    }
    panic!("unattached observer operation {op_id} was not reconciled and settled");
}
