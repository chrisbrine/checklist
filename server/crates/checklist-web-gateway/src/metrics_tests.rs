use std::sync::Arc;
use std::time::Duration;

use crate::{config::Config, identity::Identity, proxy, tests, transport, upstream};
use axum::body::Body;
use axum::extract::State;
use axum::http::{Method, Request, StatusCode, header};
use checklist_domain::gateway_metrics::{GatewayMetrics, GatewayRejection, GatewayUpstreamError};
use checklist_domain::metrics::PROMETHEUS_CONTENT_TYPE;
use tracing::instrument::WithSubscriber as _;
use tracing_subscriber::prelude::*;

struct VecCollector(Arc<parking_lot_free::Buf>);

mod parking_lot_free {
    use std::sync::Mutex;
    #[derive(Default)]
    pub(super) struct Buf(pub(super) Mutex<Vec<u8>>);
}

impl std::io::Write for VecCollector {
    fn write(&mut self, chunk: &[u8]) -> std::io::Result<usize> {
        self.0.0.lock().unwrap().extend_from_slice(chunk);
        Ok(chunk.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn gateway_operator_listen_config_requires_loopback() {
    let mut cfg = tests::config();
    cfg.operator_listen_addr = Some("127.0.0.1:9101".parse().unwrap());
    assert!(cfg.validate_for_test().is_ok());

    cfg.operator_listen_addr = Some("0.0.0.0:9101".parse().unwrap());
    assert!(cfg.validate_for_test().is_err());

    cfg.operator_listen_addr = Some("172.24.0.2:9101".parse().unwrap());
    assert!(cfg.validate_for_test().is_err());
}

fn seeded_gateway_metrics() -> Arc<GatewayMetrics> {
    let metrics = Arc::new(GatewayMetrics::new());
    metrics.record_request("bootstrap", "GET", 200, Duration::from_millis(8));
    metrics.record_request(
        "SECRET_UNKNOWN_PATH",
        "SECRET_VERB",
        403,
        Duration::from_millis(2),
    );
    metrics.record_rejection(GatewayRejection::Csrf);
    metrics.record_upstream_error(GatewayUpstreamError::Timeout);
    metrics
}

#[tokio::test]
async fn gateway_operator_router_serves_metrics_and_rejects_query_or_post() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let metrics = seeded_gateway_metrics();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, transport::operator_router(metrics)).await;
    });

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let ok = client
        .get(format!("http://{addr}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(
        ok.headers()[reqwest::header::CONTENT_TYPE],
        PROMETHEUS_CONTENT_TYPE
    );
    assert_eq!(ok.headers()[reqwest::header::CACHE_CONTROL], "no-store");
    let body = ok.text().await.unwrap();
    for needle in [
        r#"checklist_web_gateway_http_requests_total{route="bootstrap",method="GET",status_class="2xx"} 1"#,
        r#"checklist_web_gateway_http_requests_total{route="other",method="OTHER",status_class="4xx"} 1"#,
        r#"checklist_web_gateway_rejections_total{reason="csrf"} 1"#,
        r#"checklist_web_gateway_upstream_errors_total{reason="timeout"} 1"#,
        "checklist_web_gateway_active_streams 0",
    ] {
        assert!(body.contains(needle), "missing {needle} in:\n{body}");
    }
    assert!(!body.contains("SECRET_UNKNOWN_PATH") && !body.contains("SECRET_VERB"));

    let query = client
        .get(format!("http://{addr}/metrics?cookie=SECRET_COOKIE"))
        .send()
        .await
        .unwrap();
    assert_eq!(query.status(), StatusCode::BAD_REQUEST);
    let post = client
        .post(format!("http://{addr}/metrics"))
        .send()
        .await
        .unwrap();
    assert_eq!(post.status(), StatusCode::METHOD_NOT_ALLOWED);
    task.abort();
}

fn assert_gateway_span_and_metrics(raw: &str, prom: &str) {
    assert!(prom.contains(r#"checklist_web_gateway_rejections_total{reason="edge_auth"} 1"#));
    assert!(prom.contains(
        r#"checklist_web_gateway_http_requests_total{route="refused",method="GET",status_class="4xx"} 1"#
    ));
    for secret in [
        "SECRET_BROWSER_TOKEN",
        "SECRET_COOKIE_VALUE",
        "WRONG_EDGE_SECRET_XYZ",
    ] {
        assert!(!raw.contains(secret), "leaked {secret} in spans:\n{raw}");
        assert!(
            !prom.contains(secret),
            "leaked {secret} in metrics:\n{prom}"
        );
    }
    let lines: Vec<serde_json::Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let span = lines
        .iter()
        .find(|v| {
            v["target"] == "checklist_web_gateway::http" && v["span"]["name"] == "gateway_request"
        })
        .unwrap_or_else(|| panic!("missing gateway_request span in:\n{raw}"));
    assert_eq!(span["span"]["route"], "refused");
    assert_eq!(span["span"]["caller"], "unverified");
    assert_eq!(span["span"]["method"], "GET");
    assert_eq!(span["span"]["status"], 403);
    assert!(
        span["span"]["correlation_id"]
            .as_str()
            .is_some_and(|s| s.len() == 36)
    );
}

#[tokio::test]
async fn gateway_dispatch_denies_metrics_on_browser_ingress_and_emits_bounded_spans() {
    let cfg = Config::fixture("127.0.0.1:1".parse().unwrap());
    let api = upstream::fixture("127.0.0.1:1".parse().unwrap());
    let (identity, _) = Identity::fixture(&cfg, &api, uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let secret = b"fixture-edge-secret-0123456789abcdef".to_vec();
    let gw = Arc::new(proxy::Gateway::new(cfg, secret, api, identity).unwrap());

    let shared = Arc::new(parking_lot_free::Buf::default());
    let handle = Arc::clone(&shared);
    let sub = tracing_subscriber::registry()
        .with(tracing_subscriber::filter::filter_fn(|m| {
            m.target().starts_with("checklist_web_gateway")
        }))
        .with(tracing_subscriber::EnvFilter::new("info"))
        .with(
            tracing_subscriber::fmt::layer()
                .json()
                .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
                .with_writer(move || VecCollector(Arc::clone(&handle))),
        );

    let req = Request::builder()
        .method(Method::GET)
        .uri("/metrics?token=SECRET_BROWSER_TOKEN")
        .header(
            header::COOKIE,
            "__Host-checklist-session=SECRET_COOKIE_VALUE",
        )
        .header("x-checklist-edge-token", "WRONG_EDGE_SECRET_XYZ")
        .body(Body::empty())
        .unwrap();
    let resp = proxy::dispatch(State(Arc::clone(&gw)), req)
        .with_subscriber(sub)
        .await;
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    let raw = String::from_utf8(shared.0.lock().unwrap().clone()).unwrap();
    assert_gateway_span_and_metrics(&raw, &gw.metrics.render_prometheus());
}
