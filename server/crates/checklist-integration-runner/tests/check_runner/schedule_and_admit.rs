//! Integration tests for automatic global scheduling, on-demand check admission,
//! join-in-flight semantics, and scope-projected observer settlement (`CL-747`).

use std::sync::Arc;

use checklist_integration_core::{FakeSourceConfig, NormalizedExternalState};
use checklist_integration_runner::{
    CheckScope, CheckStartRequest, HandoffCollector, IntegrationCheckRunner,
    SERVICE_INTEGRATION_CHECK_PRINCIPAL, ScheduleSkipReason, ScheduledCheckOutcome,
    maybe_enqueue_scheduled_global_check, start_or_join_check,
};
use checklist_store_integrations::{CheckRunRecord, CheckRunState, CheckRunTrigger};
use serde_json::Value;
use time::{Duration, OffsetDateTime};

use crate::support::{
    TestHarness,
    probes::ToggleAdmissionGate,
    sources::{build_registry, mock_item, mock_scope, valid_token_behavior},
};

fn two_project_config(ts: OffsetDateTime) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_sched_ok".into(), valid_token_behavior("sched-bot"));
    cfg.scopes.push(mock_scope("acme/alpha-app"));
    cfg.scopes.push(mock_scope("acme/beta-secret"));
    cfg.items.insert(
        "acme/alpha-app".into(),
        vec![mock_item(
            "acme/alpha-app",
            "101",
            NormalizedExternalState::Open,
            ts,
        )],
    );
    cfg.items.insert(
        "acme/beta-secret".into(),
        vec![
            mock_item("acme/beta-secret", "201", NormalizedExternalState::Open, ts),
            mock_item("acme/beta-secret", "202", NormalizedExternalState::Open, ts),
        ],
    );
    cfg
}

async fn seed_two_project_links(fx: &TestHarness) {
    let conn_id = fx
        .create_encrypted_connection("tok_sched_ok", "sched-bot")
        .await;
    fx.create_link(&conn_id, "proj-alpha", "acme/alpha-app", 25)
        .await;
    fx.create_link(&conn_id, "proj-beta", "acme/beta-secret", 25)
        .await;
}

#[checklist_test_pg::integration_test]
async fn automatic_global_check_respects_interval_rolls_all_projects_and_starts_zero_agent_turns() {
    let t0 = OffsetDateTime::now_utc();
    let fx = TestHarness::start(build_registry(two_project_config(t0))).await;
    seed_two_project_links(&fx).await;

    let gate = Arc::new(ToggleAdmissionGate::open());
    let collector = Arc::new(HandoffCollector::new());
    let runner = IntegrationCheckRunner::new(
        fx.store.clone(),
        Arc::new(fx.edge_client.clone()),
        gate.clone(),
        collector.clone(),
    );

    let enqueued = match maybe_enqueue_scheduled_global_check(&fx.store, gate.as_ref(), t0)
        .await
        .expect("schedule check")
    {
        ScheduledCheckOutcome::Enqueued(run) => run,
        other => panic!("expected enqueued run, got {other:?}"),
    };
    assert_eq!(enqueued.triggered_by, SERVICE_INTEGRATION_CHECK_PRINCIPAL);
    assert_eq!(enqueued.trigger, CheckRunTrigger::Schedule);
    assert_eq!(
        maybe_enqueue_scheduled_global_check(&fx.store, gate.as_ref(), t0)
            .await
            .unwrap(),
        ScheduledCheckOutcome::Skipped(ScheduleSkipReason::AlreadyActive)
    );

    let finished = runner.execute_run(&enqueued.id).await.expect("execute run");
    assert_automatic_run_output(&fx, &finished, collector.len()).await;
    assert_interval_and_off_and_failed_retry(&fx, gate.as_ref(), &finished).await;
    fx.teardown().await;
}

async fn assert_automatic_run_output(
    fx: &TestHarness,
    finished: &CheckRunRecord,
    collected: usize,
) {
    assert_eq!(finished.state, CheckRunState::Succeeded);
    assert_eq!((finished.links_total, finished.links_done), (2, 2));
    assert_eq!((finished.counts.new, finished.counts.failed), (3, 0));
    assert_eq!(finished.per_link_results.len(), 2);
    assert_eq!(finished.per_link_results[0].project_id, "proj-alpha");
    assert_eq!(finished.per_link_results[1].project_id, "proj-beta");
    assert_eq!(collected, 3);
    let op_count: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM checklist.operations")
        .fetch_one(&fx.pool)
        .await
        .expect("count operations");
    assert_eq!(op_count, 0);
}

async fn assert_interval_and_off_and_failed_retry(
    fx: &TestHarness,
    gate: &ToggleAdmissionGate,
    finished: &CheckRunRecord,
) {
    let anchor = finished.started_at.expect("started_at");
    let too_soon =
        maybe_enqueue_scheduled_global_check(&fx.store, gate, anchor + Duration::hours(47))
            .await
            .expect("before 48h");
    assert!(matches!(
        too_soon,
        ScheduledCheckOutcome::Skipped(ScheduleSkipReason::IntervalNotElapsed { .. })
    ));

    let saved = fx.store.save_installation_settings(None, 1).await.unwrap();
    assert_eq!(
        maybe_enqueue_scheduled_global_check(&fx.store, gate, anchor + Duration::hours(100))
            .await
            .unwrap(),
        ScheduledCheckOutcome::Skipped(ScheduleSkipReason::Disabled)
    );
    let _ = fx
        .store
        .save_installation_settings(Some(24.0), saved.settings_revision)
        .await
        .unwrap();
    assert_failed_auto_retry_wait(fx, gate, anchor + Duration::hours(24)).await;
}

async fn assert_failed_auto_retry_wait(
    fx: &TestHarness,
    gate: &ToggleAdmissionGate,
    due_at: OffsetDateTime,
) {
    let next_run = match maybe_enqueue_scheduled_global_check(&fx.store, gate, due_at)
        .await
        .unwrap()
    {
        ScheduledCheckOutcome::Enqueued(run) => run,
        other => panic!("expected due run at 24h, got {other:?}"),
    };
    let (failed_run, _) = fx
        .store
        .finish_check_run(&next_run.id, false, Default::default(), &[])
        .await
        .unwrap();
    let failed_at = failed_run.finished_at.expect("finished_at");
    let within_cooldown =
        maybe_enqueue_scheduled_global_check(&fx.store, gate, failed_at + Duration::minutes(30))
            .await
            .unwrap();
    let after_cooldown =
        maybe_enqueue_scheduled_global_check(&fx.store, gate, failed_at + Duration::minutes(61))
            .await
            .unwrap();
    assert!(matches!(
        within_cooldown,
        ScheduledCheckOutcome::Skipped(ScheduleSkipReason::IntervalNotElapsed { .. })
    ));
    assert!(matches!(after_cooldown, ScheduledCheckOutcome::Enqueued(_)));
}

#[checklist_test_pg::integration_test]
async fn on_demand_global_and_project_join_in_flight_settle_with_project_filtered_receipts() {
    let t0 = OffsetDateTime::now_utc();
    let fx = TestHarness::start(build_registry(two_project_config(t0))).await;
    seed_two_project_links(&fx).await;

    let owner_op = fx.insert_observer_operation("owner:chris", None).await;
    let agent_global_op = fx.insert_observer_operation("agent:orch-1", None).await;
    let agent_proj_op = fx
        .insert_observer_operation("agent:worker-a", Some("proj-alpha"))
        .await;

    let first = admit_req(
        &fx,
        CheckScope::Global,
        CheckRunTrigger::Owner,
        "owner:chris",
        owner_op,
    )
    .await;
    let dup_global = admit_req(
        &fx,
        CheckScope::Global,
        CheckRunTrigger::Agent,
        "agent:orch-1",
        agent_global_op,
    )
    .await;
    let joined_proj = admit_req(
        &fx,
        CheckScope::Project("proj-alpha".into()),
        CheckRunTrigger::Agent,
        "agent:worker-a",
        agent_proj_op,
    )
    .await;

    assert!(!first.joined && dup_global.joined && joined_proj.joined);
    assert_eq!(dup_global.run_id, first.run_id);
    assert_eq!(joined_proj.run_id, first.run_id);
    assert_eq!(dup_global.operation_id, Some(agent_global_op));
    assert_eq!(joined_proj.operation_id, Some(agent_proj_op));

    let runner = fx.open_runner(Arc::new(HandoffCollector::new()));
    let finished = runner.execute_run(&first.run_id).await.unwrap();
    assert_eq!(finished.state, CheckRunState::Succeeded);

    assert_scoped_receipts(&fx, owner_op, agent_proj_op).await;
    fx.teardown().await;
}

async fn admit_req(
    fx: &TestHarness,
    scope: CheckScope,
    trigger: CheckRunTrigger,
    who: &str,
    op_id: uuid::Uuid,
) -> checklist_integration_runner::CheckStartAccepted {
    start_or_join_check(
        &fx.store,
        &CheckStartRequest {
            scope,
            trigger,
            triggered_by: who.into(),
            observer_operation_id: Some(op_id),
        },
    )
    .await
    .expect("admit check")
}

async fn assert_scoped_receipts(fx: &TestHarness, owner_op: uuid::Uuid, proj_op: uuid::Uuid) {
    let owner_receipt = fetch_op_receipt(fx, owner_op).await;
    let proj_receipt = fetch_op_receipt(fx, proj_op).await;
    assert_eq!(owner_receipt["counts"]["new"].as_u64(), Some(3));
    assert_eq!(
        owner_receipt["per_link_results"].as_array().unwrap().len(),
        2
    );
    assert_eq!(proj_receipt["counts"]["new"].as_u64(), Some(1));
    assert_eq!(
        proj_receipt["per_link_results"].as_array().unwrap().len(),
        1
    );
    let proj_text = serde_json::to_string(&proj_receipt).unwrap();
    assert!(!proj_text.contains("beta-secret"));
    assert!(!proj_text.contains("proj-beta"));
}

async fn fetch_op_receipt(fx: &TestHarness, op_id: uuid::Uuid) -> Value {
    let (_, result) = fx.fetch_observer_outcome(op_id).await;
    result.expect("fetch settled receipt")
}
