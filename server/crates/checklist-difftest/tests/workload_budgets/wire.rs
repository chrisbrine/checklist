//! PostgreSQL v3 loopback wire metrics and proxy handle.

use super::wire_relay::run_accept_loop;
use sqlx::postgres::{PgConnectOptions, PgSslMode};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use tokio::{net::TcpListener, task::JoinHandle};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct WireSnapshot {
    pub(crate) simple_queries: u64,
    pub(crate) extended_executes: u64,
    pub(crate) syncs: u64,
    pub(crate) data_rows: u64,
    pub(crate) pg_result_bytes: u64,
    pub(crate) pg_wire_response_bytes: u64,
    pub(crate) tx_count: u64,
    pub(crate) tx_total_us: u64,
    pub(crate) tx_max_us: u64,
    pub(crate) tx_p95_us: u64,
}

impl WireSnapshot {
    pub(crate) fn query_count(&self) -> u64 {
        self.simple_queries + self.extended_executes
    }

    pub(crate) fn round_trips(&self) -> u64 {
        self.simple_queries + self.syncs
    }
}

pub(crate) struct WireMetrics {
    recording: AtomicBool,
    pub(super) simple_queries: AtomicU64,
    pub(super) extended_executes: AtomicU64,
    pub(super) syncs: AtomicU64,
    pub(super) data_rows: AtomicU64,
    pub(super) pg_result_bytes: AtomicU64,
    pub(super) pg_wire_response_bytes: AtomicU64,
    tx_durations_us: Mutex<Vec<u64>>,
}

impl Default for WireMetrics {
    fn default() -> Self {
        Self {
            recording: AtomicBool::new(true),
            simple_queries: AtomicU64::new(0),
            extended_executes: AtomicU64::new(0),
            syncs: AtomicU64::new(0),
            data_rows: AtomicU64::new(0),
            pg_result_bytes: AtomicU64::new(0),
            pg_wire_response_bytes: AtomicU64::new(0),
            tx_durations_us: Mutex::new(Vec::new()),
        }
    }
}

impl WireMetrics {
    pub(crate) fn set_recording(&self, enabled: bool) {
        self.recording.store(enabled, Ordering::SeqCst);
    }

    pub(crate) fn reset(&self) {
        self.simple_queries.store(0, Ordering::SeqCst);
        self.extended_executes.store(0, Ordering::SeqCst);
        self.syncs.store(0, Ordering::SeqCst);
        self.data_rows.store(0, Ordering::SeqCst);
        self.pg_result_bytes.store(0, Ordering::SeqCst);
        self.pg_wire_response_bytes.store(0, Ordering::SeqCst);
        self.tx_durations_us.lock().unwrap().clear();
    }

    pub(crate) fn snapshot(&self) -> WireSnapshot {
        let mut durs = self.tx_durations_us.lock().unwrap().clone();
        durs.sort_unstable();
        let tx_count = durs.len() as u64;
        let tx_total_us = durs.iter().copied().sum();
        let tx_max_us = durs.last().copied().unwrap_or(0);
        let tx_p95_us = percentile_u64(&durs, 95);
        WireSnapshot {
            simple_queries: self.simple_queries.load(Ordering::SeqCst),
            extended_executes: self.extended_executes.load(Ordering::SeqCst),
            syncs: self.syncs.load(Ordering::SeqCst),
            data_rows: self.data_rows.load(Ordering::SeqCst),
            pg_result_bytes: self.pg_result_bytes.load(Ordering::SeqCst),
            pg_wire_response_bytes: self.pg_wire_response_bytes.load(Ordering::SeqCst),
            tx_count,
            tx_total_us,
            tx_max_us,
            tx_p95_us,
        }
    }

    pub(super) fn is_recording(&self) -> bool {
        self.recording.load(Ordering::Relaxed)
    }

    pub(super) fn push_tx_us(&self, us: u64) {
        if self.is_recording() {
            self.tx_durations_us.lock().unwrap().push(us);
        }
    }
}

pub(crate) struct WorkloadWireProxy {
    port: u16,
    pub(crate) metrics: Arc<WireMetrics>,
    accept_task: JoinHandle<()>,
}

impl Drop for WorkloadWireProxy {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

impl WorkloadWireProxy {
    pub(crate) async fn start(upstream_opts: &PgConnectOptions) -> Self {
        let upstream = (
            upstream_opts.get_host().to_owned(),
            upstream_opts.get_port(),
        );
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let metrics = Arc::new(WireMetrics::default());
        let accept_task = tokio::spawn(run_accept_loop(listener, upstream, metrics.clone()));
        Self {
            port,
            metrics,
            accept_task,
        }
    }

    pub(crate) fn connect_options(&self, base: &PgConnectOptions, db: &str) -> PgConnectOptions {
        base.clone()
            .database(db)
            .host("127.0.0.1")
            .port(self.port)
            .ssl_mode(PgSslMode::Disable)
    }
}

fn percentile_u64(sorted: &[u64], pct: usize) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let idx = (sorted.len() * pct).div_ceil(100).saturating_sub(1);
    sorted[idx.min(sorted.len() - 1)]
}
