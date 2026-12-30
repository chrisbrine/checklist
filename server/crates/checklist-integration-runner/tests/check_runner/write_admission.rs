//! Integration test for closed write-admission waiting, resume, real PostgreSQL
//! maintenance-fence probing, and zero DB locks held during HTTP edge I/O (`CL-747`).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use checklist_integration_core::{FakeSourceConfig, NormalizedExternalState};
use checklist_integration_runner::{
    CheckRunEvent, CheckScope, CheckStartRequest, HandoffCollector, IntegrationCheckRunner,
    PrimaryWriteAdmissionGate, RunnerConfig, WriteAdmissionGate, WriteAdmissionStatus,
    start_or_join_check,
};
use checklist_store_integrations::{
    CheckRunState, CheckRunTrigger, CheckRunWaitReason, IntegrationStore,
};
use time::OffsetDateTime;

use crate::support::{
    TestHarness,
    probes::{EventRecorder, LockInspectingEdge, ToggleAdmissionGate},
    sources::{build_registry, mock_item, mock_scope, valid_token_behavior},
};

#[checklist_test_pg::integration_test]
async fn closed_write_admission_waits_holds_zero_locks_during_io_and_resumes_cleanly() {
    let t0 = OffsetDateTime::now_utc();
    let fx = TestHarness::start(build_registry(wait_source_config(t0))).await;
    verify_primary_gate_against_real_fence(&fx).await;

    let conn_id = fx
        .create_encrypted_connection("tok_wait_ok", "wait-bot")
        .await;
    fx.create_link(&conn_id, "proj-alpha", "acme/wait-repo", 25)
        .await;
    let op_id = fx
        .insert_observer_operation("agent:wait-test", Some("proj-alpha"))
        .await;
    let accepted = start_or_join_check(
        &fx.store,
        &CheckStartRequest {
            scope: CheckScope::Project("proj-alpha".into()),
            trigger: CheckRunTrigger::Agent,
            triggered_by: "agent:wait-test".into(),
            observer_operation_id: Some(op_id),
        },
    )
    .await
    .expect("admit check");

    assert_wait_zero_locks_and_resume(&fx, &accepted.run_id).await;
    fx.teardown().await;
}

fn wait_source_config(t0: OffsetDateTime) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_wait_ok".into(), valid_token_behavior("wait-bot"));
    cfg.scopes.push(mock_scope("acme/wait-repo"));
    cfg.items.insert(
        "acme/wait-repo".into(),
        vec![mock_item(
            "acme/wait-repo",
            "11",
            NormalizedExternalState::Open,
            t0,
        )],
    );
    cfg
}

async fn assert_wait_zero_locks_and_resume(fx: &TestHarness, run_id: &str) {
    let gate = Arc::new(ToggleAdmissionGate::open());
    gate.set(WriteAdmissionStatus::Closed(
        CheckRunWaitReason::BackupCapture,
    ));
    let lock_edge = Arc::new(LockInspectingEdge::new(
        fx.edge_client.clone(),
        fx.pool.clone(),
    ));
    let events = Arc::new(EventRecorder::default());
    let runner = Arc::new(
        IntegrationCheckRunner::new(
            fx.store.clone(),
            lock_edge.clone(),
            gate.clone(),
            Arc::new(HandoffCollector::new()),
        )
        .with_config(RunnerConfig {
            admission_poll_interval: Duration::from_millis(20),
            max_admission_wait: Some(Duration::from_secs(5)),
            ..RunnerConfig::default()
        })
        .with_event_sink(events.clone()),
    );

    let id = run_id.to_owned();
    let task = tokio::spawn(async move { runner.execute_run(&id).await });
    wait_until_run_waiting(&fx.store, run_id).await;
    let waiting = fx.store.get_check_run(run_id).await.expect("get waiting");
    assert_eq!(waiting.state, CheckRunState::Waiting);
    assert_eq!(waiting.wait_reason, Some(CheckRunWaitReason::BackupCapture));
    assert!(gate.probe_count() >= 1);

    gate.set(WriteAdmissionStatus::Open);
    let finished = task.await.expect("join runner").expect("run succeeds");
    assert_eq!(finished.state, CheckRunState::Succeeded);
    assert_eq!(finished.wait_reason, None);
    assert_eq!(finished.counts.new, 1);
    assert!(lock_edge.call_count() >= 2);
    assert_eq!(lock_edge.max_observed_locks(), 0);
    assert!(events.snapshot().iter().any(|ev| matches!(
        ev,
        CheckRunEvent::Waiting {
            reason: CheckRunWaitReason::BackupCapture,
            ..
        }
    )));
}

async fn verify_primary_gate_against_real_fence(fx: &TestHarness) {
    let quiescing = Arc::new(AtomicBool::new(false));
    let real_gate = PrimaryWriteAdmissionGate::new(fx.primary.clone(), Arc::clone(&quiescing));
    assert_eq!(
        real_gate.check_admission().await,
        WriteAdmissionStatus::Open
    );

    let excl_tx = checklist_store_core::begin_exclusive(&fx.pool)
        .await
        .expect("hold exclusive maintenance fence");
    assert_eq!(
        real_gate.check_admission().await,
        WriteAdmissionStatus::Closed(CheckRunWaitReason::BackupCapture)
    );
    drop(excl_tx);
    assert_eq!(
        real_gate.check_admission().await,
        WriteAdmissionStatus::Open
    );

    quiescing.store(true, Ordering::Release);
    assert_eq!(
        real_gate.check_admission().await,
        WriteAdmissionStatus::Closed(CheckRunWaitReason::Quiescence)
    );
}

async fn wait_until_run_waiting(store: &IntegrationStore, run_id: &str) {
    for _ in 0..50 {
        if let Ok(row) = store.get_check_run(run_id).await
            && row.state == CheckRunState::Waiting
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    panic!("check run never entered waiting state");
}
