//! Zero-allocation pure-Rust Prometheus text exposition primitives (`CL-1020`).

mod format;
pub use format::{
    ProviderLabel, valid_operator_metrics_request, write_header, write_histogram_snapshot,
    write_sample,
};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use format::write_sample_with_extra;

/// Prometheus text exposition content type (version 0.0.4).
pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Fixed upper bounds (milliseconds) for HTTP, egress, and S3 latency histograms.
const LATENCY_BUCKETS_MS: [u64; 11] = [5, 10, 25, 50, 100, 250, 500, 1_000, 2_500, 5_000, 10_000];

/// Lock-free fixed-bucket latency histogram backed by relaxed atomics.
pub struct AtomicHistogram {
    buckets: [AtomicU64; 12],
    sum_micros: AtomicU64,
    count: AtomicU64,
}

impl AtomicHistogram {
    pub const fn new() -> Self {
        Self {
            buckets: [const { AtomicU64::new(0) }; 12],
            sum_micros: AtomicU64::new(0),
            count: AtomicU64::new(0),
        }
    }

    pub fn observe(&self, elapsed: Duration) {
        let micros = u64::try_from(elapsed.as_micros()).unwrap_or(u64::MAX);
        let idx = bucket_index(micros);
        self.buckets[idx].fetch_add(1, Ordering::Relaxed);
        self.sum_micros.fetch_add(micros, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn count(&self) -> u64 {
        self.count.load(Ordering::Relaxed)
    }

    pub fn snapshot(&self) -> ([u64; 12], u64) {
        let mut counts = [0_u64; 12];
        for (slot, bucket) in counts.iter_mut().zip(&self.buckets) {
            *slot = bucket.load(Ordering::Relaxed);
        }
        (counts, self.sum_micros.load(Ordering::Relaxed))
    }

    pub fn write_series(&self, out: &mut String, name: &str, labels: &[(&str, &str)]) {
        let (counts, sum_micros) = self.snapshot();
        write_histogram_snapshot(out, name, labels, &counts, sum_micros);
    }
}

impl Default for AtomicHistogram {
    fn default() -> Self {
        Self::new()
    }
}

fn bucket_index(micros: u64) -> usize {
    for (idx, ms) in LATENCY_BUCKETS_MS.iter().enumerate() {
        if micros <= ms.saturating_mul(1_000) {
            return idx;
        }
    }
    LATENCY_BUCKETS_MS.len()
}

/// Bounded HTTP method label (never raw caller-supplied method strings).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum HttpMethod {
    Get = 0,
    Post = 1,
    Put = 2,
    Delete = 3,
    Head = 4,
    Other = 5,
}

impl HttpMethod {
    pub const COUNT: usize = 6;
    pub const ALL: [Self; Self::COUNT] = [
        Self::Get,
        Self::Post,
        Self::Put,
        Self::Delete,
        Self::Head,
        Self::Other,
    ];

    pub fn from_name(method: &str) -> Self {
        match method {
            "GET" => Self::Get,
            "POST" => Self::Post,
            "PUT" => Self::Put,
            "DELETE" => Self::Delete,
            "HEAD" => Self::Head,
            _ => Self::Other,
        }
    }

    pub const fn as_str(self) -> &'static str {
        const LABELS: [&str; HttpMethod::COUNT] = ["GET", "POST", "PUT", "DELETE", "HEAD", "OTHER"];
        LABELS[self as usize]
    }
}

/// Bounded HTTP status class label.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum StatusClass {
    S2xx = 0,
    S3xx = 1,
    S4xx = 2,
    S5xx = 3,
    Other = 4,
}

impl StatusClass {
    pub const COUNT: usize = 5;
    pub const ALL: [Self; Self::COUNT] =
        [Self::S2xx, Self::S3xx, Self::S4xx, Self::S5xx, Self::Other];

    pub const fn from_status(status: u16) -> Self {
        match status {
            200..=299 => Self::S2xx,
            300..=399 => Self::S3xx,
            400..=499 => Self::S4xx,
            500..=599 => Self::S5xx,
            _ => Self::Other,
        }
    }

    pub const fn as_str(self) -> &'static str {
        const LABELS: [&str; StatusClass::COUNT] = ["2xx", "3xx", "4xx", "5xx", "other"];
        LABELS[self as usize]
    }
}

struct RouteSlot {
    cells: [[AtomicHistogram; StatusClass::COUNT]; HttpMethod::COUNT],
}

const fn empty_status_row() -> [AtomicHistogram; StatusClass::COUNT] {
    [const { AtomicHistogram::new() }; StatusClass::COUNT]
}

impl RouteSlot {
    const fn new() -> Self {
        Self {
            cells: [const { empty_status_row() }; HttpMethod::COUNT],
        }
    }
}

/// Fixed-cardinality HTTP request counter and latency histogram matrix.
pub struct HttpMetrics<const R: usize> {
    routes: [RouteSlot; R],
}

impl<const R: usize> HttpMetrics<R> {
    pub const fn new() -> Self {
        Self {
            routes: [const { RouteSlot::new() }; R],
        }
    }

    pub fn record(&self, route: usize, method: HttpMethod, status: StatusClass, elapsed: Duration) {
        let idx = route.min(R - 1);
        self.routes[idx].cells[method as usize][status as usize].observe(elapsed);
    }

    pub fn write_prometheus(&self, out: &mut String, prefix: &str, route_names: &[&str; R]) {
        let req_name = format!("{prefix}_http_requests_total");
        let dur_name = format!("{prefix}_http_request_duration_seconds");
        write_header(
            out,
            &req_name,
            "Total HTTP requests by bounded route, method, and status class.",
            "counter",
        );
        self.write_counts(out, &req_name, route_names);
        write_header(
            out,
            &dur_name,
            "HTTP request latency in seconds by bounded route, method, and status class.",
            "histogram",
        );
        self.write_histograms(out, &dur_name, route_names);
    }

    fn write_counts(&self, out: &mut String, metric: &str, route_names: &[&str; R]) {
        for (route_idx, route) in route_names.iter().enumerate() {
            self.write_route_counts(out, metric, route_idx, route);
        }
    }

    fn write_route_counts(&self, out: &mut String, metric: &str, route_idx: usize, route: &str) {
        self.visit_route_cells(route_idx, route, |labels, hist| {
            write_sample(out, metric, &labels, hist.count());
        });
    }

    fn write_histograms(&self, out: &mut String, metric: &str, route_names: &[&str; R]) {
        for (route_idx, route) in route_names.iter().enumerate() {
            self.write_route_histograms(out, metric, route_idx, route);
        }
    }

    fn write_route_histograms(
        &self,
        out: &mut String,
        metric: &str,
        route_idx: usize,
        route: &str,
    ) {
        self.visit_route_cells(route_idx, route, |labels, hist| {
            hist.write_series(out, metric, &labels);
        });
    }

    fn visit_route_cells(
        &self,
        route_idx: usize,
        route: &str,
        mut emit: impl FnMut([(&str, &str); 3], &AtomicHistogram),
    ) {
        for method in HttpMethod::ALL {
            self.visit_method_cells(route_idx, route, method, &mut emit);
        }
    }

    fn visit_method_cells(
        &self,
        route_idx: usize,
        route: &str,
        method: HttpMethod,
        emit: &mut impl FnMut([(&str, &str); 3], &AtomicHistogram),
    ) {
        let cells = &self.routes[route_idx].cells[method as usize];
        for (status, hist) in StatusClass::ALL
            .into_iter()
            .map(|s| (s, &cells[s as usize]))
            .filter(|(_, h)| h.count() > 0)
        {
            emit(
                [
                    ("route", route),
                    ("method", method.as_str()),
                    ("status_class", status.as_str()),
                ],
                hist,
            );
        }
    }
}

impl<const R: usize> Default for HttpMetrics<R> {
    fn default() -> Self {
        Self::new()
    }
}

/// Fixed-size atomic counter table enforcing an exact label cardinality ceiling.
pub struct BoundedCounterTable<const N: usize> {
    counts: [AtomicU64; N],
}

impl<const N: usize> BoundedCounterTable<N> {
    pub const fn new() -> Self {
        Self {
            counts: [const { AtomicU64::new(0) }; N],
        }
    }

    pub fn inc(&self, idx: usize) {
        self.counts[idx.min(N - 1)].fetch_add(1, Ordering::Relaxed);
    }

    pub fn get(&self, idx: usize) -> u64 {
        self.counts[idx.min(N - 1)].load(Ordering::Relaxed)
    }

    pub fn write_nonzero(
        &self,
        out: &mut String,
        name: &str,
        extra: &[(&str, &str)],
        label: &str,
        labels: &[&str; N],
    ) {
        for (value, count) in labels
            .iter()
            .enumerate()
            .map(|(idx, v)| (v, self.counts[idx].load(Ordering::Relaxed)))
            .filter(|(_, c)| *c > 0)
        {
            write_sample_with_extra(out, name, extra, (label, value), count);
        }
    }
}

impl<const N: usize> Default for BoundedCounterTable<N> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "metrics_tests.rs"]
mod tests;
