use std::sync::{Arc, RwLock};
use std::time::Duration;

use checklist_domain::metrics::{HttpMethod, PROMETHEUS_CONTENT_TYPE};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tracing::instrument::WithSubscriber as _;
use tracing_subscriber::EnvFilter;

use crate::backend::BucketNames;

use super::metrics::{
    TransferMetrics, TransferRoute, build_subscriber, classify_transfer_route,
    serve_operator_metrics,
};

#[derive(Clone, Default)]
struct StringBuffer(Arc<RwLock<String>>);

impl std::io::Write for StringBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .write()
            .unwrap()
            .push_str(&String::from_utf8_lossy(bytes));
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

async fn send_raw(addr: std::net::SocketAddr, req: &str) -> String {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    let mut resp = Vec::new();
    stream.read_to_end(&mut resp).await.unwrap();
    String::from_utf8(resp).unwrap()
}

#[tokio::test]
async fn operator_metrics_listener_serves_prometheus_and_rejects_bad_requests() {
    let metrics = Arc::new(TransferMetrics::new());
    metrics.record_request(
        TransferRoute::ManagedDownload,
        HttpMethod::Get,
        200,
        Duration::from_millis(25),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(serve_operator_metrics(listener, Arc::clone(&metrics)));

    let ok = send_raw(addr, "GET /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
    assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
    assert!(ok.contains(&format!("Content-Type: {PROMETHEUS_CONTENT_TYPE}\r\n")));
    assert!(ok.contains("Cache-Control: no-store\r\n"));
    assert!(ok.contains(
        r#"checklist_transfer_edge_http_requests_total{route="managed_download",method="GET",status_class="2xx"} 1"#
    ));

    let post = send_raw(addr, "POST /metrics HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
    assert!(
        post.starts_with("HTTP/1.1 405 Method Not Allowed\r\n"),
        "{post}"
    );

    let other = send_raw(addr, "GET /other HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").await;
    assert!(other.starts_with("HTTP/1.1 404 Not Found\r\n"), "{other}");

    let with_query = send_raw(
        addr,
        "GET /metrics?X-Amz-Signature=SECRET_SIG HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
    )
    .await;
    assert!(
        with_query.starts_with("HTTP/1.1 404 Not Found\r\n"),
        "{with_query}"
    );

    task.abort();
}

#[test]
fn classify_transfer_route_maps_buckets_without_raw_keys() {
    let buckets = BucketNames::new("checklist-managed", "checklist-exports").unwrap();
    assert_eq!(
        classify_transfer_route(
            true,
            "/checklist-managed/staging/SECRET_KEY_1/a.bin",
            &buckets
        ),
        TransferRoute::ManagedUpload
    );
    assert_eq!(
        classify_transfer_route(false, "/checklist-managed/projects/SECRET_KEY_2", &buckets),
        TransferRoute::ManagedDownload
    );
    assert_eq!(
        classify_transfer_route(
            false,
            "/checklist-exports/portable/EXP_SECRET/part-1",
            &buckets
        ),
        TransferRoute::ExportDownload
    );
    assert_eq!(
        classify_transfer_route(
            true,
            "/checklist-exports/portable/EXP_SECRET/part-1",
            &buckets
        ),
        TransferRoute::Other
    );
}

#[test]
fn transfer_metrics_track_active_gauge_garage_ops_and_hide_secrets() {
    let metrics = Arc::new(TransferMetrics::new());
    {
        let _g1 = metrics.enter_transfer();
        let _g2 = metrics.enter_transfer();
        assert!(
            metrics
                .render_prometheus()
                .contains("checklist_transfer_edge_active_transfers 2")
        );
    }
    metrics.record_garage_op(true, true, Duration::from_millis(14));
    metrics.record_garage_op(false, false, Duration::from_millis(85));
    metrics.record_request(
        TransferRoute::Refused,
        HttpMethod::from_name("SECRET_VERB"),
        403,
        Duration::from_millis(2),
    );
    let rendered = metrics.render_prometheus();
    for needle in [
        "checklist_transfer_edge_active_transfers 0",
        r#"checklist_transfer_edge_garage_operations_total{op="put",outcome="ok"} 1"#,
        r#"checklist_transfer_edge_garage_operations_total{op="get",outcome="error"} 1"#,
        r#"checklist_transfer_edge_garage_operation_duration_seconds_bucket{op="put",le="+Inf"} 1"#,
        r#"checklist_transfer_edge_http_requests_total{route="refused",method="OTHER",status_class="4xx"} 1"#,
    ] {
        assert!(
            rendered.contains(needle),
            "missing {needle} in:\n{rendered}"
        );
    }
    assert!(!rendered.contains("SECRET_VERB"));
}

#[tokio::test]
async fn transfer_edge_tracing_subscriber_filters_target_and_omits_secrets() {
    let buf = StringBuffer::default();
    let writer = buf.clone();
    let sub = build_subscriber(move || writer.clone(), EnvFilter::new("info"));

    let cid = uuid::Uuid::new_v4();
    async move {
        let span = tracing::info_span!(
            target: "checklist_transfer_edge::transfer",
            "transfer_request",
            correlation_id = %cid,
            route = TransferRoute::ManagedUpload.as_str(),
            method = "PUT",
            status = 200_u16,
        );
        let _entered = span.enter();
        tracing::info!(target: "checklist_transfer_edge::garage", op = "put", "garage_done");
        tracing::warn!(target: "sqlx::query", "SELECT secret_grant_token FROM grants");
        tracing::error!(target: "hyper::proto", "SECRET_HEADER_LINE");
    }
    .with_subscriber(sub)
    .await;

    let raw = buf.0.read().unwrap().clone();
    assert!(
        !raw.contains("secret_grant_token"),
        "foreign target leaked: {raw}"
    );
    assert!(
        !raw.contains("SECRET_HEADER_LINE"),
        "foreign target leaked: {raw}"
    );
    let lines: Vec<Value> = raw
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert!(
        lines.iter().all(|v| v["target"]
            .as_str()
            .is_some_and(|t| t.starts_with("checklist_transfer_edge::"))),
        "{raw}"
    );
    let closed = lines
        .iter()
        .find(|v| v["target"] == "checklist_transfer_edge::transfer")
        .unwrap();
    assert_eq!(closed["span"]["route"], "managed_upload");
    assert_eq!(closed["span"]["method"], "PUT");
    assert_eq!(closed["span"]["status"], 200);
}
