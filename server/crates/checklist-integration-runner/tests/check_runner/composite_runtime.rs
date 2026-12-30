//! End-to-end PG 19 tests verifying `CompositeLinkProcessor` + `IntegrationRuntime`
//! wiring (`CL-747` runner + `CL-748` Draft intake + `CL-750` activity notes) and
//! queued on-demand run pickup / spawn deduplication in `server_hook`.

use std::sync::{Arc, atomic::AtomicBool};
use std::time::Duration;

use checklist_integration_core::{FakeSourceConfig, NormalizedExternalState};
use checklist_integration_runner::{
    CheckScope, CheckStartRequest, IntegrationRuntime, start_or_join_check,
};
use checklist_store_integrations::{
    CheckRunRecord, CheckRunState, CheckRunTrigger, IntegrationStore,
};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::support::{
    TestHarness,
    sources::{build_registry, mock_item, mock_scope, valid_token_behavior},
};

fn composite_source_config(t0: OffsetDateTime, item_id: &str) -> FakeSourceConfig {
    let mut cfg = FakeSourceConfig::default();
    cfg.credentials
        .insert("tok_comp_ok".into(), valid_token_behavior("comp-bot"));
    cfg.scopes.push(mock_scope("acme/comp-repo"));
    cfg.items.insert(
        "acme/comp-repo".into(),
        vec![mock_item(
            "acme/comp-repo",
            item_id,
            NormalizedExternalState::Open,
            t0,
        )],
    );
    cfg
}

async fn start_composite_runtime(item_id: &str) -> (TestHarness, IntegrationRuntime) {
    let t0 = OffsetDateTime::now_utc();
    let registry = build_registry(composite_source_config(t0, item_id));
    let fx = TestHarness::start(Arc::clone(&registry)).await;
    let conn_id = fx
        .create_encrypted_connection("tok_comp_ok", "comp-bot")
        .await;
    fx.create_link(&conn_id, "proj-alpha", "acme/comp-repo", 25)
        .await;
    let runtime = IntegrationRuntime::from_edge_client(
        fx.primary.clone(),
        fx.store.clone(),
        Arc::new(AtomicBool::new(false)),
        registry,
        fx.edge_client.clone(),
    );
    (fx, runtime)
}

#[checklist_test_pg::integration_test]
async fn integration_runtime_composite_processor_creates_draft_ticket_and_deduplicates_repeat() {
    let (fx, runtime) = start_composite_runtime("808").await;

    let first = fx.admit_owner_global_check().await;
    let run1 = runtime.runner().execute_run(&first.run_id).await.unwrap();
    assert_eq!(run1.state, CheckRunState::Succeeded);
    assert_eq!(run1.counts.new, 1);

    let draft_count = count_alpha_drafts(&fx).await;
    assert_eq!(draft_count, 1);

    let second = fx.admit_owner_global_check().await;
    let run2 = runtime.runner().execute_run(&second.run_id).await.unwrap();
    assert_eq!(run2.state, CheckRunState::Succeeded);
    assert_eq!((run2.counts.new, run2.counts.skipped), (0, 1));

    fx.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn maintenance_tick_picks_up_queued_on_demand_runs_and_deduplicates_spawns() {
    let (fx, runtime) = start_composite_runtime("909").await;
    disable_automatic_schedule(&fx.store).await;

    let op_id = fx
        .insert_observer_operation("agent:on-demand", Some("proj-alpha"))
        .await;
    let queued = start_or_join_check(
        &fx.store,
        &CheckStartRequest {
            scope: CheckScope::Project("proj-alpha".into()),
            trigger: CheckRunTrigger::Agent,
            triggered_by: "agent:on-demand".into(),
            observer_operation_id: Some(op_id),
        },
    )
    .await
    .expect("admit queued project check");
    assert_eq!(queued.state, CheckRunState::Queued);

    runtime.maintenance_tick().await;
    let finished = wait_for_run_done(&fx.store, &queued.run_id).await;
    assert_eq!(finished.state, CheckRunState::Succeeded);
    assert_eq!(finished.counts.new, 1);
    assert_eq!(count_alpha_drafts(&fx).await, 1);
    assert_observer_succeeded(&fx, op_id).await;
    assert_integration_events(&fx, &queued.run_id, Some("proj-alpha"), "project").await;

    verify_direct_spawn_dedup(&fx, &runtime).await;
    fx.teardown().await;
}

async fn verify_direct_spawn_dedup(fx: &TestHarness, runtime: &IntegrationRuntime) {
    let global = fx.admit_owner_global_check().await;
    assert_eq!(global.state, CheckRunState::Queued);
    assert!(runtime.spawn_check_run(global.run_id.clone()));
    assert!(!runtime.spawn_check_run(global.run_id.clone()));
    let finished = wait_for_run_done(&fx.store, &global.run_id).await;
    assert_eq!(finished.state, CheckRunState::Succeeded);
    assert_eq!((finished.counts.new, finished.counts.skipped), (0, 1));
    assert_integration_events(fx, &global.run_id, None, "owner").await;
}

async fn disable_automatic_schedule(store: &IntegrationStore) {
    let settings = store
        .get_installation_settings()
        .await
        .expect("load settings");
    store
        .save_installation_settings(None, settings.settings_revision)
        .await
        .expect("disable automatic checks");
}

async fn count_alpha_drafts(fx: &TestHarness) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*)::bigint FROM checklist.tickets
         WHERE project_id = 'proj-alpha' AND readiness = 'draft'",
    )
    .fetch_one(&fx.pool)
    .await
    .expect("count draft tickets")
}

async fn assert_observer_succeeded(fx: &TestHarness, op_id: Uuid) {
    let (state, result) = fx.fetch_observer_outcome(op_id).await;
    assert_eq!(state, "succeeded");
    let body = result.expect("observer result JSON");
    assert_eq!(body["counts"]["new"], 1);
}

async fn wait_for_run_done(store: &IntegrationStore, run_id: &str) -> CheckRunRecord {
    for _ in 0..80 {
        let row = store.get_check_run(run_id).await.expect("get check run");
        if matches!(row.state, CheckRunState::Succeeded | CheckRunState::Failed) {
            return row;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("queued check run {run_id} did not finish in time");
}

async fn assert_integration_events(
    fx: &TestHarness,
    run_id: &str,
    expected_project: Option<&str>,
    expected_visibility: &str,
) {
    let expected = [
        "integration_check_started",
        "integration_check_progress",
        "integration_check_finished",
    ];
    for _ in 0..80 {
        let rows: Vec<(String, Option<String>, String)> = sqlx::query_as(
            "SELECT kind, project_id, visibility FROM checklist.events
             WHERE entity_kind = 'integration' AND entity_id = $1
             ORDER BY seq ASC",
        )
        .bind(run_id)
        .fetch_all(&fx.pool)
        .await
        .expect("query integration events");
        if rows.len() >= expected.len() {
            verify_event_rows(&rows, &expected, expected_project, expected_visibility);
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("expected integration events for run {run_id} were not published");
}

fn verify_event_rows(
    rows: &[(String, Option<String>, String)],
    expected: &[&str],
    expected_project: Option<&str>,
    expected_visibility: &str,
) {
    let kinds: Vec<&str> = rows.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(kinds, expected);
    for (_, project_id, visibility) in rows {
        assert_eq!(project_id.as_deref(), expected_project);
        assert_eq!(visibility, expected_visibility);
    }
}
