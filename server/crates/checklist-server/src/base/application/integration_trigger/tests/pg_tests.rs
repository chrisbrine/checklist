//! Disposable PG 19 end-to-end tests for idle silence and on-access integration sync (`CL-1030`).

use super::super::*;
use super::pg_fixture::{
    MockEdgeCounts, PgFixture, sample_action_input, seed_pg_fixture, start_mock_edge,
};
use super::send_status;
use crate::base::application::{backup_schedule, maintenance::maintenance_turn};
use axum::{
    http::Method,
    routing::{get, post},
};
use checklist_integration_edge::{EdgeClientConfig, IntegrationEdgeClient};
use checklist_store_core::Lane;
use checklist_store_integrations::{
    ActionOutboxState, CheckRunScopeKind, CheckRunState, enqueue_action,
};
use checklist_store_runtime::production::HealthNotes;
use sqlx::PgPool;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

async fn wait_until(label: &str, pred: impl AsyncFn() -> bool) {
    for _ in 0..150 {
        if pred().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {label}");
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn idle_server_maintenance_turn_does_not_start_due_sync_or_pending_writeback(pool: PgPool) {
    let fx = seed_pg_fixture(&pool).await;
    let mut schedule = backup_schedule::ScheduleTurns::new(None);
    for _ in 0..3 {
        maintenance_turn(&fx.store, &mut schedule, HealthNotes::Withheld).await;
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let run_count: i64 =
        sqlx::query_scalar("SELECT count(*)::bigint FROM checklist.integration_check_runs")
            .fetch_one(&pool)
            .await
            .unwrap();
    let state: String =
        sqlx::query_scalar("SELECT state FROM checklist.integration_actions WHERE id = $1")
            .bind(&fx.action_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(
        run_count, 0,
        "idle maintenance_turn must not enqueue integration checks"
    );
    assert_eq!(
        state, "pending",
        "idle maintenance_turn must not drain write-back actions"
    );
}

#[sqlx::test(migrations = false)]
#[ignore = "requires disposable PostgreSQL"]
async fn on_access_runs_due_sync_and_writeback_then_uses_fast_path_and_invalidates_on_mutations(
    pool: PgPool,
) {
    let fx = seed_pg_fixture(&pool).await;
    let (edge_url, secret, counts, edge_task) = start_mock_edge().await;
    let edge = IntegrationEdgeClient::new(EdgeClientConfig::new(edge_url, secret)).unwrap();
    let rt = Arc::new(IntegrationRuntime::from_edge_client(
        fx.store.primary(),
        fx.store.integrations().clone(),
        Arc::new(AtomicBool::new(false)),
        shared_provider_registry(),
        edge,
    ));
    let trigger = OnAccessTrigger::new(
        fx.store.primary().identity(),
        Arc::new(ServerIntegrationPass::Server {
            store: Arc::clone(&fx.store),
            fixed: Some(rt),
        }),
    );
    let router = build_pg_test_router(&fx, trigger.clone());

    assert_pg_exclusions_and_initial_sync(&fx, &router, &counts).await;
    assert_pg_fast_path(&router, &counts).await;
    assert_pg_mutation_invalidation(&router, &counts).await;
    trigger.stop();
    edge_task.abort();
}

async fn assert_pg_exclusions_and_initial_sync(
    fx: &PgFixture,
    router: &Router,
    counts: &MockEdgeCounts,
) {
    for path in [
        "/health/live",
        "/health/ready",
        "/v1/healthz",
        "/v1/unauth",
        "/v1/forbidden",
    ] {
        let _ = send_status(router, Method::GET, path).await;
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(counts.snapshot(), (0, 0));

    assert_eq!(
        send_status(router, Method::GET, "/v1/projects").await,
        StatusCode::OK
    );
    wait_until("scheduled sync + first write-back", async || {
        initial_sync_finished(fx).await
    })
    .await;
    assert_eq!(counts.snapshot(), (1, 1));
}

async fn initial_sync_finished(fx: &PgFixture) -> bool {
    let run = fx
        .store
        .integrations()
        .latest_finished_check_run(CheckRunScopeKind::Global, None)
        .await
        .unwrap();
    let acts = fx
        .store
        .integrations()
        .list_ticket_actions("proj-1", "task-1", 10)
        .await
        .unwrap();
    run.is_some_and(|r| r.state == CheckRunState::Succeeded)
        && acts
            .iter()
            .any(|a| a.id == fx.action_id && a.state == ActionOutboxState::Applied)
}

async fn assert_pg_fast_path(router: &Router, counts: &MockEdgeCounts) {
    assert_eq!(
        send_status(router, Method::GET, "/v1/projects").await,
        StatusCode::OK
    );
    tokio::time::sleep(Duration::from_millis(80)).await;
    for _ in 0..50 {
        assert_eq!(
            send_status(router, Method::GET, "/v1/projects").await,
            StatusCode::OK
        );
    }
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert_eq!(counts.snapshot(), (1, 1));
}

async fn assert_pg_mutation_invalidation(router: &Router, counts: &MockEdgeCounts) {
    assert_eq!(
        send_status(router, Method::POST, "/v1/commands/enqueue_rollback").await,
        StatusCode::CONFLICT
    );
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(counts.snapshot(), (1, 1));

    assert_eq!(
        send_status(router, Method::POST, "/v1/commands/enqueue_commit").await,
        StatusCode::OK
    );
    wait_until(
        "second write-back applied via mutation invalidation",
        async || counts.snapshot() == (1, 2),
    )
    .await;
}

fn build_pg_test_router(fx: &PgFixture, trigger: AccessIntegrationTrigger) -> Router {
    let ids = Arc::new((fx.item_id.clone(), fx.link_id.clone(), fx.conn_id.clone()));
    let (s_rb, i_rb) = (Arc::clone(&fx.store), Arc::clone(&ids));
    let (s_ok, i_ok) = (Arc::clone(&fx.store), ids);
    let app = Router::new()
        .route("/health/live", get(|| async { StatusCode::OK }))
        .route("/health/ready", get(|| async { StatusCode::OK }))
        .route("/v1/healthz", get(|| async { StatusCode::OK }))
        .route("/v1/unauth", get(|| async { StatusCode::UNAUTHORIZED }))
        .route("/v1/forbidden", get(|| async { StatusCode::FORBIDDEN }))
        .route("/v1/projects", get(|| async { StatusCode::OK }))
        .route(
            "/v1/commands/enqueue_rollback",
            post(move || enqueue_route(Arc::clone(&s_rb), Arc::clone(&i_rb), "marker-rb", false)),
        )
        .route(
            "/v1/commands/enqueue_commit",
            post(move || enqueue_route(Arc::clone(&s_ok), Arc::clone(&i_ok), "marker-2", true)),
        );
    layer(app, trigger)
}

async fn enqueue_route(
    store: Arc<Store>,
    ids: Arc<(String, String, String)>,
    marker: &'static str,
    commit: bool,
) -> StatusCode {
    let (mut tx, _) = store.primary().begin(Lane::Write).await.unwrap();
    let _ = enqueue_action(
        &mut tx,
        &sample_action_input(&ids.0, &ids.1, &ids.2, marker),
    )
    .await
    .unwrap();
    if commit {
        tx.commit().await.unwrap();
        StatusCode::OK
    } else {
        StatusCode::CONFLICT
    }
}
