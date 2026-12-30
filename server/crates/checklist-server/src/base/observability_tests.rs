use std::{path::PathBuf, time::Duration};

use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode, header},
    routing::get,
};
use checklist_api_registry::{
    metrics::{RefusalSurface, http_observability_layer, server_metrics},
    profiling::{self, ProfilingControl},
};
use checklist_domain::metrics::PROMETHEUS_CONTENT_TYPE;
use checklist_integration_edge::metrics::{
    IntegrationWorkKind, IntegrationWorkOutcome, add_integration_queue_depth,
    record_integration_work,
};
use checklist_object_operations::backend::metrics::{S3Op, record_s3_op};
use object_store::aws::AmazonS3Builder;
use sqlx::postgres::PgPoolOptions;
use tower::ServiceExt as _;
use tracing::instrument::WithSubscriber as _;
use tracing_subscriber::{EnvFilter, filter::filter_fn, fmt::format::FmtSpan, prelude::*};

use super::{
    framing::{FrameBudget, FrameKind},
    health::Probes,
    logging_tests::Capture,
    routing,
    settings::{Profile, Settings},
};

fn dummy_probes(profiling: ProfilingControl) -> Probes {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let pool = PgPoolOptions::new()
        .connect_lazy("postgres://u:p@127.0.0.1:1/db")
        .unwrap();
    let bucket = AmazonS3Builder::new()
        .with_endpoint("http://127.0.0.1:1")
        .with_allow_http(true)
        .with_region("us-east-1")
        .with_bucket_name("fixture")
        .with_access_key_id("a")
        .with_secret_access_key("b")
        .build()
        .unwrap();
    let mut probes = Probes::new(pool, bucket, false);
    probes.attach_profiling(profiling);
    probes
}

async fn send_empty(app: &Router, method: Method, path: &str) -> axum::response::Response {
    app.clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn operator_router_serves_expanded_metrics_and_rejects_bad_scrapes() {
    server_metrics().record_refusal(RefusalSurface::Mcp, "FORBIDDEN");
    record_s3_op(S3Op::Head, true, Duration::from_millis(6));
    add_integration_queue_depth(IntegrationWorkKind::Intake, 1);
    record_integration_work(
        "github",
        IntegrationWorkKind::Intake,
        IntegrationWorkOutcome::RateLimited429,
    );

    let app = routing::health_ingress(dummy_probes(ProfilingControl::default()).operator_routes());
    let resp = send_empty(&app, Method::GET, "/metrics").await;
    add_integration_queue_depth(IntegrationWorkKind::Intake, -1);
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()[header::CONTENT_TYPE],
        PROMETHEUS_CONTENT_TYPE
    );
    assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    let body = String::from_utf8(
        to_bytes(resp.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    for needle in [
        "checklist_health_requests_total",
        "checklist_server_http_requests_total",
        "checklist_refusals_total",
        "checklist_sse_active_streams",
        "checklist_s3_operations_total",
        r#"checklist_integration_queue_depth{kind="intake"}"#,
        r#"checklist_integration_events_total{provider="github",kind="intake",outcome="rate_limited_429"}"#,
    ] {
        assert!(body.contains(needle), "missing {needle} in /metrics");
    }

    assert_eq!(
        send_empty(&app, Method::HEAD, "/metrics").await.status(),
        StatusCode::METHOD_NOT_ALLOWED
    );
    assert_eq!(
        send_empty(&app, Method::GET, "/metrics?token=SECRET_QUERY")
            .await
            .status(),
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn client_ingress_denies_operator_metrics_and_profiling_routes() {
    let inner = Router::new().fallback(|| async { StatusCode::OK });
    let app = routing::application_ingress(inner, FrameBudget::default(), FrameKind::Ordinary);
    for (method, path) in [
        (Method::GET, "/metrics"),
        (Method::GET, "/readyz"),
        (Method::GET, "/health/ready"),
        (Method::GET, "/profiling/jemalloc"),
        (Method::POST, "/profiling/jemalloc/activate"),
        (Method::POST, "/profiling/jemalloc/deactivate"),
        (Method::POST, "/profiling/jemalloc/dump"),
    ] {
        assert_eq!(
            send_empty(&app, method, path).await.status(),
            StatusCode::NOT_FOUND,
            "path={path}"
        );
    }
}

#[test]
fn settings_enforce_loopback_operator_listener_and_profiling_defaults() {
    let mut cfg = Settings::default();
    assert!(!cfg.jemalloc_profiling);
    assert!(cfg.jemalloc_profile_dir.is_none());

    cfg.profile = Profile::LocalHttp;
    cfg.operator_listen_addr = ([0, 0, 0, 0], 8081).into();
    assert_eq!(
        cfg.validate().err(),
        Some("operator listener must bind to loopback")
    );

    cfg.operator_listen_addr = ([127, 0, 0, 1], 8081).into();
    cfg.jemalloc_profile_dir = Some(PathBuf::from("relative/profiles"));
    assert_eq!(
        cfg.validate_profiling().err(),
        Some("jemalloc profile directory must be absolute")
    );
}

fn span_capture_subscriber(capture: Capture) -> impl tracing::Subscriber + Send + Sync {
    tracing_subscriber::registry()
        .with(filter_fn(|m| m.target().starts_with("checklist_server::")))
        .with(EnvFilter::new("info"))
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_span_events(FmtSpan::CLOSE)
                .with_writer(move || capture.clone()),
        )
}

#[tokio::test]
async fn http_observability_layer_emits_bounded_tracing_spans_without_secrets() {
    let capture = Capture::default();
    let subscriber = span_capture_subscriber(capture.clone());
    let router = http_observability_layer(Router::new().route(
        "/v1/projects/{project}/tickets/{ticket}",
        get(|| async {
            tracing::info!(target: "checklist_server::read", "probe_handled");
            StatusCode::OK
        }),
    ));
    let req = Request::builder()
        .uri("/v1/projects/SECRET_PROJ_999/tickets/KEY-999?token=BEARER_XYZ")
        .header(header::AUTHORIZATION, "Bearer TOP_SECRET_HDR_TOKEN")
        .body(Body::empty())
        .unwrap();
    let resp = router
        .oneshot(req)
        .with_subscriber(subscriber)
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    let lines = capture.lines();
    let serialized = format!("{lines:?}");
    for forbidden in [
        "SECRET_PROJ_999",
        "KEY-999",
        "BEARER_XYZ",
        "TOP_SECRET_HDR_TOKEN",
        "/v1/",
    ] {
        assert!(!serialized.contains(forbidden), "leaked {forbidden}");
    }
    let close = lines
        .iter()
        .find(|v| v["target"] == "checklist_server::http" && v["span"]["name"] == "http_request")
        .unwrap_or_else(|| panic!("missing http_request span close in: {serialized}"));
    assert_eq!(close["span"]["route"], "read");
    assert_eq!(close["span"]["method"], "GET");
    assert_eq!(close["span"]["status"], 200);
    assert!(
        close["span"]["request_id"]
            .as_str()
            .is_some_and(|s| s.len() == 36)
    );
}

#[tokio::test]
async fn jemalloc_profiling_is_disabled_by_default_and_operator_gated() {
    let disabled = ProfilingControl::new(false, None);
    assert!(disabled.metrics_snapshot().is_none());
    let app = profiling::routes(disabled);
    for (method, path) in [
        (Method::GET, "/profiling/jemalloc"),
        (Method::POST, "/profiling/jemalloc/activate"),
        (Method::POST, "/profiling/jemalloc/deactivate"),
        (Method::POST, "/profiling/jemalloc/dump"),
    ] {
        let resp = send_empty(&app, method, path).await;
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED, "path={path}");
        assert_eq!(resp.headers()[header::CACHE_CONTROL], "no-store");
    }
}

#[cfg(all(target_os = "linux", feature = "jemalloc-profiling"))]
#[tokio::test]
async fn jemalloc_profiling_enabled_reports_stats_and_enforces_private_dump_dir() {
    assert!(ProfilingControl::compiled());
    let enabled = ProfilingControl::new(true, Some(PathBuf::from("/tmp")));
    let snap = enabled.metrics_snapshot().expect("jemalloc stats snapshot");
    assert!(snap.allocated_bytes > 0);
    assert!(snap.resident_bytes > 0);
    assert!(!snap.profiling_active);

    let prof_app = profiling::routes(enabled);
    let status = send_empty(&prof_app, Method::GET, "/profiling/jemalloc").await;
    assert_eq!(status.status(), StatusCode::OK);
    let parsed: serde_json::Value =
        serde_json::from_slice(&to_bytes(status.into_body(), 65536).await.unwrap()).unwrap();
    assert_eq!(parsed["compiled"], true);
    assert_eq!(parsed["enabled"], true);
    assert_eq!(parsed["active"], false);

    // World-writable /tmp fails the mode-0700 privacy check before calling mallctl.
    let dump = send_empty(&prof_app, Method::POST, "/profiling/jemalloc/dump").await;
    assert_eq!(dump.status(), StatusCode::FORBIDDEN);
}
