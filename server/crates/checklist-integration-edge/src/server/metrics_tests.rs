use std::collections::BTreeMap;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use axum::http::StatusCode;
use checklist_domain::metrics::PROMETHEUS_CONTENT_TYPE;
use checklist_integration_core::IntegrationProviderRegistry;
use serde_json::Value;
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tracing::instrument::WithSubscriber as _;
use tracing_subscriber::{EnvFilter, filter::filter_fn, fmt::format::FmtSpan, prelude::*};
use uuid::Uuid;

use super::{EdgeService, EdgeServiceParts};
use crate::auth::{BridgeSecret, EDGE_SIGNATURE_HEADER, EDGE_TIMESTAMP_HEADER};
use crate::config::{CliArgs, EdgeConfig};
use crate::credentials::IntegrationKeyRing;
use crate::egress::{EgressConfig, EgressHttpClient};
use crate::metrics::{
    EdgeMetrics, EgressErrorReason, IntegrationWorkKind, IntegrationWorkOutcome,
    add_integration_queue_depth, record_integration_work, write_integration_work_metrics,
};
use crate::protocol::{ConsumeHandleRequest, ROUTE_CONSUME_HANDLE, ROUTE_METRICS};
use crate::rate_limit::RateLimitScheduler;

#[derive(Clone)]
struct ChannelSink(mpsc::Sender<String>);

impl std::io::Write for ChannelSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(String::from_utf8_lossy(data).into_owned());
        Ok(data.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn build_service() -> (Arc<EdgeService>, BridgeSecret) {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let secret = BridgeSecret::from_bytes(vec![0x55u8; 32]).unwrap();
    let registry = Arc::new(IntegrationProviderRegistry::builder().build());
    let rate_limiter = Arc::new(RateLimitScheduler::from_registry(&registry));
    let egress = Arc::new(EgressHttpClient::new(EgressConfig::default()).unwrap());
    let svc = EdgeService::new(EdgeServiceParts {
        server_id: Uuid::new_v4(),
        store_incarnation: Uuid::new_v4(),
        key_ring: IntegrationKeyRing::from_single_key(1, [0x22u8; 32]).unwrap(),
        bridge_secret: secret.clone(),
        registry,
        egress,
        rate_limiter,
        vault: None,
        app_flow_exchangers: BTreeMap::new(),
        internal_ca_pem: None,
    })
    .unwrap();
    (Arc::new(svc), secret)
}

async fn spawn_router(router: axum::Router) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (addr, task)
}

async fn assert_operator_metrics(client: &reqwest::Client, op_addr: std::net::SocketAddr) {
    let op_ok = client
        .get(format!("http://{op_addr}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(op_ok.status(), StatusCode::OK);
    assert_eq!(
        op_ok.headers()[reqwest::header::CONTENT_TYPE],
        PROMETHEUS_CONTENT_TYPE
    );
    let op_bad = client
        .get(format!("http://{op_addr}/metrics?secret=1"))
        .send()
        .await
        .unwrap();
    assert_eq!(op_bad.status(), StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn metrics_enforces_bridge_hmac_and_loopback_operator_routes() {
    let (svc, secret) = build_service();
    let (bridge_addr, bridge_task) = spawn_router(EdgeService::router(Arc::clone(&svc))).await;
    let (op_addr, op_task) = spawn_router(EdgeService::operator_router(Arc::clone(&svc))).await;
    let client = reqwest::Client::builder().no_proxy().build().unwrap();

    let unmapped = client
        .get(format!("http://{bridge_addr}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(unmapped.status(), StatusCode::NOT_FOUND);
    let unauth = client
        .get(format!("http://{bridge_addr}{ROUTE_METRICS}"))
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let ts = OffsetDateTime::now_utc().unix_timestamp();
    let sig = secret.sign_request("GET", ROUTE_METRICS, ts, &[]);
    let authed = client
        .get(format!("http://{bridge_addr}{ROUTE_METRICS}"))
        .header(EDGE_TIMESTAMP_HEADER, ts.to_string())
        .header(EDGE_SIGNATURE_HEADER, sig)
        .send()
        .await
        .unwrap();
    assert_eq!(authed.status(), StatusCode::OK);
    assert_eq!(
        authed.headers()[reqwest::header::CONTENT_TYPE],
        PROMETHEUS_CONTENT_TYPE
    );
    assert_eq!(authed.headers()[reqwest::header::CACHE_CONTROL], "no-store");
    assert!(
        authed
            .text()
            .await
            .unwrap()
            .contains("checklist_integration_edge_http_requests_total")
    );

    assert_operator_metrics(&client, op_addr).await;
    bridge_task.abort();
    op_task.abort();
}

#[test]
fn operator_listen_config_requires_loopback_address() {
    let base = [
        "checklist-integration-edge",
        "--listen",
        "127.0.0.1:9101",
        "--server-id",
        "11111111-1111-4111-8111-111111111111",
        "--store-incarnation",
        "22222222-2222-4222-8222-222222222222",
        "--integration-key-file",
        "/tmp/key",
        "--bridge-secret-file",
        "/tmp/secret",
    ];
    let mut bad = base.to_vec();
    bad.extend(["--operator-listen", "0.0.0.0:9102"]);
    assert!(EdgeConfig::from_cli(&CliArgs::parse_from_test(bad)).is_err());

    let mut good = base.to_vec();
    good.extend(["--operator-listen", "127.0.0.1:9102"]);
    let cfg = EdgeConfig::from_cli(&CliArgs::parse_from_test(good)).unwrap();
    assert_eq!(cfg.operator_listen, Some("127.0.0.1:9102".parse().unwrap()));
}

#[test]
fn outbound_and_work_metrics_bound_cardinality_and_hide_secrets() {
    let m = EdgeMetrics::new();
    m.record_outbound_ok("github", 200, Duration::from_millis(12));
    m.record_outbound_ok("github", 429, Duration::from_millis(45));
    m.record_outbound_err(
        "ghp_SECRET_PROVIDER_TOKEN",
        EgressErrorReason::SsrfBlocked,
        Duration::from_millis(3),
    );
    let text = m.render_prometheus();
    for needle in [
        r#"checklist_integration_edge_outbound_requests_total{provider="github",status_class="2xx"} 1"#,
        r#"checklist_integration_edge_outbound_requests_total{provider="github",status_class="4xx"} 1"#,
        r#"checklist_integration_edge_outbound_rate_limited_total{provider="github"} 1"#,
        r#"checklist_integration_edge_outbound_errors_total{provider="other",reason="ssrf_blocked"} 1"#,
        r#"checklist_integration_edge_outbound_request_duration_seconds_bucket{provider="github",le="+Inf"} 2"#,
    ] {
        assert!(text.contains(needle), "missing {needle} in:\n{text}");
    }
    assert!(!text.contains("SECRET_PROVIDER_TOKEN"));

    add_integration_queue_depth(IntegrationWorkKind::Writeback, 1);
    record_integration_work(
        "secret_unknown_provider",
        IntegrationWorkKind::Writeback,
        IntegrationWorkOutcome::Retry,
    );
    let mut work = String::new();
    write_integration_work_metrics(&mut work);
    add_integration_queue_depth(IntegrationWorkKind::Writeback, -1);
    assert!(work.contains(r#"checklist_integration_queue_depth{kind="writeback"}"#));
    assert!(work.contains(
        r#"checklist_integration_events_total{provider="other",kind="writeback",outcome="retry"}"#
    ));
    assert!(!work.contains("secret_unknown_provider"));
}

#[tokio::test]
async fn edge_http_span_emits_bounded_fields_without_secret_leakage() {
    let (svc, secret) = build_service();
    let (tx, rx) = mpsc::channel();
    let sink = ChannelSink(tx);
    let sub = tracing_subscriber::registry()
        .with(filter_fn(|m| {
            m.target().starts_with("checklist_integration_edge::")
        }))
        .with(EnvFilter::new("info"))
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_span_events(FmtSpan::CLOSE)
                .with_writer(move || sink.clone()),
        );

    let req_body = serde_json::to_vec(&ConsumeHandleRequest {
        correlation_id: "corr-safe-123".to_owned(),
        provider_id: "github".to_owned(),
        caller_principal: "owner-principal".to_owned(),
        connection_id: "conn-1".to_owned(),
        credential_handle: "fixture-handle-aaaa-1111".to_owned(),
    })
    .unwrap();
    let ts = OffsetDateTime::now_utc().unix_timestamp();
    let sig = secret.sign_request("POST", ROUTE_CONSUME_HANDLE, ts, &req_body);
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(EDGE_TIMESTAMP_HEADER, ts.to_string().parse().unwrap());
    headers.insert(EDGE_SIGNATURE_HEADER, sig.parse().unwrap());

    let resp = super::handlers::handle_consume_handle(
        axum::extract::State(svc),
        axum::extract::OriginalUri(ROUTE_CONSUME_HANDLE.parse().unwrap()),
        headers,
        axum::body::Bytes::from(req_body),
    )
    .with_subscriber(sub)
    .await;
    assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

    let raw: String = rx.try_iter().collect();
    assert!(
        !raw.contains("fixture-handle-aaaa-1111"),
        "leaked handle marker:\n{raw}"
    );
    assert!(!raw.contains(&sig), "leaked bridge signature:\n{raw}");
    let lines: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let closed = lines
        .iter()
        .find(|v| {
            v["target"] == "checklist_integration_edge::http" && v["span"]["name"] == "edge_request"
        })
        .unwrap_or_else(|| panic!("missing edge_request span in:\n{raw}"));
    assert_eq!(closed["span"]["route"], "consume_handle");
    assert_eq!(closed["span"]["provider"], "github");
    assert_eq!(closed["span"]["correlation_id"], "corr-safe-123");
    assert_eq!(closed["span"]["status"], 400);
}
