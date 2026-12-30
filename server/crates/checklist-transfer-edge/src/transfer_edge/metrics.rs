//! Lock-free Prometheus metrics, tracing subscriber, and loopback operator `/metrics` listener
//! for `checklist-transfer-edge` (`CL-1020`).

use std::sync::{
    Arc,
    atomic::{AtomicI64, AtomicU64, Ordering},
};
use std::time::Duration;

use checklist_domain::metrics::{
    AtomicHistogram, HttpMethod, HttpMetrics, PROMETHEUS_CONTENT_TYPE, StatusClass, write_header,
    write_sample,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;
use tracing_subscriber::{EnvFilter, filter::filter_fn, fmt::MakeWriter, prelude::*};

use crate::backend::BucketNames;

const TRANSFER_ROUTE_COUNT: usize = 5;
const TRANSFER_ROUTES: [&str; TRANSFER_ROUTE_COUNT] = [
    "managed_upload",
    "managed_download",
    "export_download",
    "refused",
    "other",
];

const OPERATOR_CONNECTIONS: usize = 8;
const OPERATOR_IO_TIMEOUT: Duration = Duration::from_secs(2);
const OPERATOR_HEAD_LIMIT: usize = 4096;

/// Fixed bounded transfer route label (never raw object keys or presigned queries).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum TransferRoute {
    ManagedUpload = 0,
    ManagedDownload = 1,
    ExportDownload = 2,
    Refused = 3,
    Other = 4,
}

impl TransferRoute {
    pub const fn as_str(self) -> &'static str {
        TRANSFER_ROUTES[self as usize]
    }
}

/// Classify an admitted transfer request into a bounded route label.
pub fn classify_transfer_route(put: bool, path: &str, buckets: &BucketNames) -> TransferRoute {
    let trimmed = path.trim_start_matches('/');
    let Some((bucket, _)) = trimmed.split_once('/') else {
        return TransferRoute::Other;
    };
    if bucket == buckets.managed() {
        return if put {
            TransferRoute::ManagedUpload
        } else {
            TransferRoute::ManagedDownload
        };
    }
    if bucket == buckets.exports() && !put {
        return TransferRoute::ExportDownload;
    }
    TransferRoute::Other
}

/// Lock-free Prometheus metrics registry for `checklist-transfer-edge`.
pub struct TransferMetrics {
    http: HttpMetrics<TRANSFER_ROUTE_COUNT>,
    active_transfers: AtomicI64,
    garage_ok: [AtomicU64; 2],
    garage_err: [AtomicU64; 2],
    garage_latency: [AtomicHistogram; 2],
}

impl TransferMetrics {
    pub const fn new() -> Self {
        Self {
            http: HttpMetrics::new(),
            active_transfers: AtomicI64::new(0),
            garage_ok: [const { AtomicU64::new(0) }; 2],
            garage_err: [const { AtomicU64::new(0) }; 2],
            garage_latency: [const { AtomicHistogram::new() }; 2],
        }
    }

    pub fn record_request(
        &self,
        route: TransferRoute,
        method: HttpMethod,
        status: u16,
        elapsed: Duration,
    ) {
        self.http.record(
            route as usize,
            method,
            StatusClass::from_status(status),
            elapsed,
        );
    }

    pub fn enter_transfer(self: &Arc<Self>) -> ActiveTransferGuard {
        self.active_transfers.fetch_add(1, Ordering::Relaxed);
        ActiveTransferGuard {
            metrics: Arc::clone(self),
        }
    }

    pub fn record_garage_op(&self, put: bool, ok: bool, elapsed: Duration) {
        let idx = usize::from(put);
        if ok {
            self.garage_ok[idx].fetch_add(1, Ordering::Relaxed);
        } else {
            self.garage_err[idx].fetch_add(1, Ordering::Relaxed);
        }
        self.garage_latency[idx].observe(elapsed);
    }

    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(2048);
        self.http
            .write_prometheus(&mut out, "checklist_transfer_edge", &TRANSFER_ROUTES);
        write_header(
            &mut out,
            "checklist_transfer_edge_active_transfers",
            "Currently active admitted object transfers.",
            "gauge",
        );
        write_sample(
            &mut out,
            "checklist_transfer_edge_active_transfers",
            &[],
            self.active_transfers.load(Ordering::Relaxed).max(0),
        );
        self.write_garage_sections(&mut out);
        out
    }

    fn write_garage_sections(&self, out: &mut String) {
        const OPS: [&str; 2] = ["get", "put"];
        write_header(
            out,
            "checklist_transfer_edge_garage_operations_total",
            "Garage S3 upstream transfer operations by op and outcome.",
            "counter",
        );
        for (idx, op) in OPS.iter().enumerate() {
            write_garage_op_counts(
                out,
                op,
                self.garage_ok[idx].load(Ordering::Relaxed),
                self.garage_err[idx].load(Ordering::Relaxed),
            );
        }
        write_header(
            out,
            "checklist_transfer_edge_garage_operation_duration_seconds",
            "Garage S3 upstream transfer duration in seconds by op.",
            "histogram",
        );
        for (idx, op) in OPS
            .iter()
            .enumerate()
            .filter(|(i, _)| self.garage_latency[*i].count() > 0)
        {
            self.garage_latency[idx].write_series(
                out,
                "checklist_transfer_edge_garage_operation_duration_seconds",
                &[("op", op)],
            );
        }
    }
}

fn write_garage_op_counts(out: &mut String, op: &str, ok: u64, err: u64) {
    if ok > 0 {
        write_sample(
            out,
            "checklist_transfer_edge_garage_operations_total",
            &[("op", op), ("outcome", "ok")],
            ok,
        );
    }
    if err > 0 {
        write_sample(
            out,
            "checklist_transfer_edge_garage_operations_total",
            &[("op", op), ("outcome", "error")],
            err,
        );
    }
}

impl Default for TransferMetrics {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII guard tracking one active admitted transfer.
pub struct ActiveTransferGuard {
    metrics: Arc<TransferMetrics>,
}

impl Drop for ActiveTransferGuard {
    fn drop(&mut self) {
        self.metrics
            .active_transfers
            .fetch_sub(1, Ordering::Relaxed);
    }
}

/// Build the strictly target-filtered JSON tracing subscriber for `checklist-transfer-edge`.
pub fn build_subscriber<W>(writer: W, filter: EnvFilter) -> impl tracing::Subscriber + Send + Sync
where
    W: for<'writer> MakeWriter<'writer> + Send + Sync + 'static,
{
    let target_gate = filter_fn(|meta| meta.target().starts_with("checklist_transfer_edge::"));
    let json_layer = tracing_subscriber::fmt::layer()
        .json()
        .with_span_events(tracing_subscriber::fmt::format::FmtSpan::CLOSE)
        .with_writer(writer);
    tracing_subscriber::registry()
        .with(target_gate)
        .with(filter)
        .with(json_layer)
}

/// Initialize the global JSON tracing subscriber for `checklist-transfer-edge`.
pub fn init_subscriber() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = build_subscriber(std::io::stdout, filter).try_init();
}

/// Serve `GET /metrics` exclusively on a bound loopback operator TCP listener.
pub async fn serve_operator_metrics(listener: TcpListener, metrics: Arc<TransferMetrics>) {
    let slots = Arc::new(Semaphore::new(OPERATOR_CONNECTIONS));
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let Ok(permit) = slots.clone().try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let metrics = Arc::clone(&metrics);
        tokio::spawn(async move {
            let _permit = permit;
            let _ = tokio::time::timeout(
                OPERATOR_IO_TIMEOUT,
                handle_operator_connection(stream, &metrics),
            )
            .await;
        });
    }
}

async fn handle_operator_connection(mut stream: TcpStream, metrics: &TransferMetrics) {
    let Some(head) = read_operator_head(&mut stream).await else {
        let _ = write_empty(&mut stream, "400 Bad Request").await;
        return;
    };
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut req = httparse::Request::new(&mut headers);
    let Ok(httparse::Status::Complete(_)) = req.parse(&head) else {
        let _ = write_empty(&mut stream, "400 Bad Request").await;
        return;
    };
    let Some(method) = req.method else {
        let _ = write_empty(&mut stream, "400 Bad Request").await;
        return;
    };
    if method != "GET" {
        let _ = write_empty(&mut stream, "405 Method Not Allowed").await;
        return;
    }
    if req.path != Some("/metrics") {
        let _ = write_empty(&mut stream, "404 Not Found").await;
        return;
    }
    let body = metrics.render_prometheus();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {PROMETHEUS_CONTENT_TYPE}\r\nCache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len(),
    );
    let _ = stream.write_all(response.as_bytes()).await;
}

async fn read_operator_head(stream: &mut TcpStream) -> Option<Vec<u8>> {
    let mut buf = [0_u8; OPERATOR_HEAD_LIMIT];
    let mut used = 0_usize;
    loop {
        let n = stream.read(&mut buf[used..]).await.ok()?;
        if n == 0 {
            return None;
        }
        used += n;
        if buf[..used].windows(4).any(|w| w == b"\r\n\r\n") {
            return Some(buf[..used].to_vec());
        }
        if used == buf.len() {
            return None;
        }
    }
}

async fn write_empty(stream: &mut TcpStream, status: &str) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await
}
