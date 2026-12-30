//! CL-997 regression tests for orphaned `running` check reclamation, stale-run schedule
//! unblocking, and unattached `integration_check_start` observer reconciliation.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration as StdDuration;

const CHECK_RUN_ADMISSION_LOCK: i64 = 0x434c_494e_5443_484b;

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

#[checklist_test_pg::integration_test]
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

#[checklist_test_pg::integration_test]
async fn concurrent_spawn_during_maintenance_reclaim_does_not_kill_live_run() {
    let quiescing = Arc::new(AtomicBool::new(false));
    let (fx, runtime) = start_orphan_runtime_with_quiescing(Arc::clone(&quiescing)).await;
    let runtime = Arc::new(runtime);
    verify_lane_gated_reclaim_vs_concurrent_spawn(&fx, &runtime).await;
    verify_busy_lane_reclaim_preserves_fresh_running_run(&fx, &runtime, &quiescing).await;
    fx.teardown().await;
}

async fn start_orphan_runtime() -> (TestHarness, IntegrationRuntime) {
    start_orphan_runtime_with_quiescing(Arc::new(AtomicBool::new(false))).await
}

async fn start_orphan_runtime_with_quiescing(
    quiescing: Arc<AtomicBool>,
) -> (TestHarness, IntegrationRuntime) {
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
    let runtime = build_runtime_with_quiescing(&fx, registry, quiescing);
    (fx, runtime)
}

pub(super) fn build_runtime(
    fx: &TestHarness,
    registry: Arc<IntegrationProviderRegistry>,
) -> IntegrationRuntime {
    build_runtime_with_quiescing(fx, registry, Arc::new(AtomicBool::new(false)))
}

fn build_runtime_with_quiescing(
    fx: &TestHarness,
    registry: Arc<IntegrationProviderRegistry>,
    quiescing: Arc<AtomicBool>,
) -> IntegrationRuntime {
    IntegrationRuntime::from_edge_client(
        Arc::clone(&fx.primary),
        fx.store.clone(),
        quiescing,
        registry,
        fx.edge_client.clone(),
    )
}

async fn verify_lane_gated_reclaim_vs_concurrent_spawn(
    fx: &TestHarness,
    runtime: &Arc<IntegrationRuntime>,
) {
    let (live_id, live_op) = seed_queued_owner_run(fx).await;
    let mut lock_tx = fx.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(CHECK_RUN_ADMISSION_LOCK)
        .execute(&mut *lock_tx)
        .await
        .unwrap();

    let rt_tick = Arc::clone(runtime);
    let tick_handle = tokio::spawn(async move { rt_tick.maintenance_tick().await });
    wait_for_advisory_lock_waiter(fx).await;

    assert!(runtime.spawn_check_run(live_id.clone()));
    tokio::time::sleep(StdDuration::from_millis(40)).await;
    assert_eq!(
        fx.store.get_check_run(&live_id).await.unwrap().state,
        CheckRunState::Queued,
        "execute_run must wait for run_lane while reclaim holds CHECK_RUN_ADMISSION_LOCK"
    );

    lock_tx.commit().await.unwrap();
    tick_handle.await.unwrap();
    wait_for_op_succeeded(fx, live_op).await;
    assert_eq!(
        fx.store.get_check_run(&live_id).await.unwrap().state,
        CheckRunState::Succeeded
    );
}

async fn verify_busy_lane_reclaim_preserves_fresh_running_run(
    fx: &TestHarness,
    runtime: &Arc<IntegrationRuntime>,
    quiescing: &AtomicBool,
) {
    let (waiting_id, waiting_op) = seed_queued_owner_run(fx).await;
    quiescing.store(true, Ordering::Release);
    assert!(runtime.spawn_check_run(waiting_id.clone()));
    wait_for_run_state(fx, &waiting_id, CheckRunState::Waiting).await;

    let fresh_running_id = insert_fresh_running_row(fx).await;
    runtime.maintenance_tick().await;
    assert_eq!(
        fx.store
            .get_check_run(&fresh_running_id)
            .await
            .unwrap()
            .state,
        CheckRunState::Running,
        "busy run_lane must not run immediate stale_before=None reclaim against fresh running runs"
    );

    quiescing.store(false, Ordering::Release);
    wait_for_op_succeeded(fx, waiting_op).await;
    wait_for_reclaimed_failed(fx, runtime, &fresh_running_id).await;
}

async fn insert_fresh_running_row(fx: &TestHarness) -> String {
    let id = Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO checklist.integration_check_runs (
             id, scope_kind, project_id, trigger, triggered_by, state,
             links_total, links_done, created_at, started_at
         ) VALUES (
             $1, 'global', NULL, 'owner', 'owner:chris', 'running',
             1, 0, clock_timestamp(), clock_timestamp()
         )",
    )
    .bind(&id)
    .execute(&fx.pool)
    .await
    .unwrap();
    id
}

async fn wait_for_reclaimed_failed(fx: &TestHarness, runtime: &IntegrationRuntime, run_id: &str) {
    for _ in 0..40 {
        runtime.maintenance_tick().await;
        if fx.store.get_check_run(run_id).await.unwrap().state == CheckRunState::Failed {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(20)).await;
    }
    panic!("orphaned running check {run_id} was not reclaimed once run_lane became free");
}

async fn seed_queued_owner_run(fx: &TestHarness) -> (String, Uuid) {
    let op = fx.insert_observer_operation("owner:chris", None).await;
    let started = fx
        .store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Global,
            project_id: None,
            trigger: CheckRunTrigger::Owner,
            triggered_by: "owner:chris".into(),
            observer_operation_id: Some(op),
        })
        .await
        .unwrap();
    (started.run.id, op)
}

async fn wait_for_advisory_lock_waiter(fx: &TestHarness) {
    for _ in 0..80 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM pg_locks WHERE locktype = 'advisory' AND granted = false",
        )
        .fetch_one(&fx.pool)
        .await
        .unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(15)).await;
    }
    panic!("maintenance_tick did not block on CHECK_RUN_ADMISSION_LOCK");
}

async fn wait_for_run_state(fx: &TestHarness, run_id: &str, expected: CheckRunState) {
    for _ in 0..80 {
        if fx.store.get_check_run(run_id).await.unwrap().state == expected {
            return;
        }
        tokio::time::sleep(StdDuration::from_millis(20)).await;
    }
    panic!("check run {run_id} did not reach state {expected:?}");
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
