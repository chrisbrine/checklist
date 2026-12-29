//! Router surface, exclusion, and fast-path tests for on-access integration triggers (`CL-1030`).

mod pg_fixture;
mod pg_tests;

use super::*;
use axum::{
    body::{Body, Bytes},
    http::{Method, Request as HttpRequest, header},
    routing::{get, post},
};
use checklist_api_identity::desktop_observations::HINTS_PATH;
use checklist_store_core::Identity;
use checklist_store_integrations::mark_integration_work_pending;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tower::ServiceExt;
use uuid::Uuid;

struct SurfaceRunner {
    passes: AtomicUsize,
    next_ms: AtomicI64,
}

impl SurfaceRunner {
    fn new(next_ms: i64) -> Arc<Self> {
        Arc::new(Self {
            passes: AtomicUsize::new(0),
            next_ms: AtomicI64::new(next_ms),
        })
    }

    async fn await_passes(&self, target: usize) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while self.passes.load(Ordering::SeqCst) < target {
            assert!(
                Instant::now() < deadline,
                "pass count stalled at {} (wanted {target})",
                self.passes.load(Ordering::SeqCst)
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

impl AccessPassRunner for SurfaceRunner {
    fn run_pass(&self) -> RunnerFuture<'_, i64> {
        Box::pin(async move {
            self.passes.fetch_add(1, Ordering::SeqCst);
            self.next_ms.load(Ordering::Acquire)
        })
    }
}

fn random_identity() -> Identity {
    Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    }
}

async fn send_status(router: &Router, method: Method, path: &str) -> StatusCode {
    let req = HttpRequest::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap();
    router.clone().oneshot(req).await.unwrap().status()
}

fn parked_sse_response() -> Response {
    let body = Body::from_stream(futures_util::stream::pending::<Result<Bytes, std::io::Error>>());
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(body)
        .unwrap()
}

fn surface_test_router(trigger: AccessIntegrationTrigger) -> Router {
    let app = Router::new()
        .route("/health/live", get(|| async { StatusCode::OK }))
        .route("/health/ready", get(|| async { StatusCode::OK }))
        .route("/health/custom", get(|| async { StatusCode::OK }))
        .route("/healthz", get(|| async { StatusCode::OK }))
        .route("/readyz", get(|| async { StatusCode::OK }))
        .route("/metrics", get(|| async { StatusCode::OK }))
        .route("/v1/healthz", get(|| async { StatusCode::OK }))
        .route("/_health/ready", get(|| async { StatusCode::OK }))
        .route("/v1/service", get(|| async { StatusCode::OK }))
        .route(
            "/v1/auth/owner/reauth/challenge",
            post(|| async { StatusCode::OK }),
        )
        .route("/v1/projects", get(|| async { StatusCode::OK }))
        .route("/v1/tickets", get(|| async { StatusCode::NOT_MODIFIED }))
        .route("/v1/integrations", get(|| async { StatusCode::OK }))
        .route(
            "/mcp",
            post(|| async { StatusCode::OK }).get(|| async { parked_sse_response() }),
        )
        .route("/v1/events", get(|| async { parked_sse_response() }))
        .route(HINTS_PATH, get(|| async { parked_sse_response() }))
        .route(
            "/v1/integrations/webhooks/gitea/link-1",
            post(|| async { StatusCode::ACCEPTED }),
        )
        .route("/v1/unauth", get(|| async { StatusCode::UNAUTHORIZED }))
        .route("/v1/forbidden", get(|| async { StatusCode::FORBIDDEN }))
        .route("/v1/conflict", post(|| async { StatusCode::CONFLICT }))
        .route(
            "/v1/error",
            get(|| async { StatusCode::INTERNAL_SERVER_ERROR }),
        );
    layer(app, trigger)
}

#[tokio::test]
async fn surfaces_trigger_asynchronously_while_health_probes_and_errors_do_not() {
    let id = random_identity();
    let runner = SurfaceRunner::new(i64::MAX);
    let trigger = OnAccessTrigger::new(
        id,
        Arc::new(ServerIntegrationPass::Custom(
            Arc::clone(&runner) as Arc<dyn AccessPassRunner>
        )),
    );
    let app = surface_test_router(trigger.clone());

    assert_excluded_paths_never_trigger(&app, &runner).await;
    assert_all_client_surfaces_trigger(&app, &runner, id).await;

    let settled = runner.passes.load(Ordering::SeqCst);
    for _ in 0..100 {
        assert_eq!(
            send_status(&app, Method::GET, "/v1/projects").await,
            StatusCode::OK
        );
    }
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(runner.passes.load(Ordering::SeqCst), settled);
    trigger.stop();
}

async fn assert_excluded_paths_never_trigger(app: &Router, runner: &SurfaceRunner) {
    let excluded = [
        (Method::GET, "/health/live", StatusCode::OK),
        (Method::GET, "/health/ready", StatusCode::OK),
        (Method::GET, "/health/custom", StatusCode::OK),
        (Method::GET, "/healthz", StatusCode::OK),
        (Method::GET, "/readyz", StatusCode::OK),
        (Method::GET, "/metrics", StatusCode::OK),
        (Method::GET, "/v1/healthz", StatusCode::OK),
        (Method::GET, "/_health/ready", StatusCode::OK),
        (Method::GET, "/v1/service", StatusCode::OK),
        (
            Method::POST,
            "/v1/auth/owner/reauth/challenge",
            StatusCode::OK,
        ),
        (Method::GET, "/v1/unauth", StatusCode::UNAUTHORIZED),
        (Method::GET, "/v1/forbidden", StatusCode::FORBIDDEN),
        (Method::GET, "/v1/missing", StatusCode::NOT_FOUND),
        (Method::POST, "/v1/conflict", StatusCode::CONFLICT),
        (Method::GET, "/v1/error", StatusCode::INTERNAL_SERVER_ERROR),
    ];
    for (method, path, expected_status) in excluded {
        assert_eq!(
            send_status(app, method, path).await,
            expected_status,
            "{path}"
        );
    }
    let forged_service = HttpRequest::builder()
        .method(Method::GET)
        .uri("/v1/service")
        .header(header::AUTHORIZATION, "Bearer forged-unvalidated-token")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        app.clone().oneshot(forged_service).await.unwrap().status(),
        StatusCode::OK
    );
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(runner.passes.load(Ordering::SeqCst), 0);
}

async fn assert_all_client_surfaces_trigger(app: &Router, runner: &SurfaceRunner, id: Identity) {
    let surfaces = [
        (Method::GET, "/v1/projects", StatusCode::OK),
        (Method::GET, "/v1/tickets", StatusCode::NOT_MODIFIED),
        (Method::GET, "/v1/integrations", StatusCode::OK),
        (Method::POST, "/mcp", StatusCode::OK),
        (Method::GET, "/mcp", StatusCode::OK),
        (Method::GET, "/v1/events", StatusCode::OK),
        (Method::GET, HINTS_PATH, StatusCode::OK),
        (
            Method::POST,
            "/v1/integrations/webhooks/gitea/link-1",
            StatusCode::ACCEPTED,
        ),
    ];
    for (idx, (method, path, expected_status)) in surfaces.into_iter().enumerate() {
        if idx > 0 {
            mark_integration_work_pending(id);
        }
        assert_eq!(
            send_status(app, method, path).await,
            expected_status,
            "{path}"
        );
        runner.await_passes(idx + 1).await;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
}
