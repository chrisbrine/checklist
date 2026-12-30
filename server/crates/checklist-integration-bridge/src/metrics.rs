//! Lock-free Prometheus metrics for integration edge, runner, and writeback (`CL-1020`).

mod work;
pub use work::{
    IntegrationWorkKind, IntegrationWorkOutcome, add_integration_queue_depth,
    record_integration_work, set_integration_queue_depth, write_integration_work_metrics,
};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use checklist_domain::metrics::{
    AtomicHistogram, BoundedCounterTable, HttpMethod, HttpMetrics, ProviderLabel, StatusClass,
    write_header, write_sample,
};

use crate::audit::EdgeRouteLabel;

const EDGE_ROUTE_COUNT: usize = 11;
const EDGE_ROUTES: [&str; EDGE_ROUTE_COUNT] = [
    "internal_health",
    "health_live",
    "health_ready",
    "stage_credential",
    "consume_handle",
    "execute",
    "refresh_oauth",
    "webhook_secret_provision",
    "webhook_verify",
    "internal_metrics",
    "unknown_route",
];

/// Bounded egress failure reasons recorded by `checklist-integration-edge`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum EgressErrorReason {
    RateLimited = 0,
    Timeout = 1,
    SsrfBlocked = 2,
    HostDisallowed = 3,
    ResponseTooLarge = 4,
    Transport = 5,
    Other = 6,
}

impl EgressErrorReason {
    const COUNT: usize = 7;
    const LABELS: [&str; Self::COUNT] = [
        "rate_limited",
        "timeout",
        "ssrf_blocked",
        "host_disallowed",
        "response_too_large",
        "transport",
        "other",
    ];
}

struct ProviderOutboundSlot {
    status: [AtomicU64; StatusClass::COUNT],
    latency: AtomicHistogram,
    rate_limited_429: AtomicU64,
    errors: BoundedCounterTable<{ EgressErrorReason::COUNT }>,
}

impl ProviderOutboundSlot {
    const fn new() -> Self {
        Self {
            status: [const { AtomicU64::new(0) }; StatusClass::COUNT],
            latency: AtomicHistogram::new(),
            rate_limited_429: AtomicU64::new(0),
            errors: BoundedCounterTable::new(),
        }
    }
}

/// Fixed-cardinality Prometheus metrics for `checklist-integration-edge`.
pub struct EdgeMetrics {
    http: HttpMetrics<EDGE_ROUTE_COUNT>,
    outbound: [ProviderOutboundSlot; ProviderLabel::COUNT],
}

impl EdgeMetrics {
    pub const fn new() -> Self {
        Self {
            http: HttpMetrics::new(),
            outbound: [const { ProviderOutboundSlot::new() }; ProviderLabel::COUNT],
        }
    }

    pub fn record_http(&self, route: EdgeRouteLabel, method: &str, status: u16, elapsed: Duration) {
        self.http.record(
            route as usize,
            HttpMethod::from_name(method),
            StatusClass::from_status(status),
            elapsed,
        );
    }

    pub fn record_outbound_ok(&self, provider_id: &str, status: u16, elapsed: Duration) {
        let provider = ProviderLabel::from_id(provider_id);
        let slot = &self.outbound[provider as usize];
        slot.status[StatusClass::from_status(status) as usize].fetch_add(1, Ordering::Relaxed);
        slot.latency.observe(elapsed);
        if status == 429 {
            slot.rate_limited_429.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_outbound_err(
        &self,
        provider_id: &str,
        reason: EgressErrorReason,
        elapsed: Duration,
    ) {
        let provider = ProviderLabel::from_id(provider_id);
        let slot = &self.outbound[provider as usize];
        slot.latency.observe(elapsed);
        slot.errors.inc(reason as usize);
        if reason == EgressErrorReason::RateLimited {
            slot.rate_limited_429.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(2048);
        self.http
            .write_prometheus(&mut out, "checklist_integration_edge", &EDGE_ROUTES);
        self.write_outbound_sections(&mut out);
        out
    }

    fn write_outbound_sections(&self, out: &mut String) {
        self.write_outbound_requests(out);
        self.write_outbound_latency(out);
        self.write_outbound_errors(out);
    }

    fn write_outbound_requests(&self, out: &mut String) {
        write_header(
            out,
            "checklist_integration_edge_outbound_requests_total",
            "Outbound provider HTTP requests by bounded provider and status class.",
            "counter",
        );
        for provider in ProviderLabel::ALL {
            self.write_provider_statuses(out, provider);
        }
    }

    fn write_provider_statuses(&self, out: &mut String, provider: ProviderLabel) {
        let slot = &self.outbound[provider as usize];
        for (class, n) in StatusClass::ALL
            .into_iter()
            .map(|c| (c, slot.status[c as usize].load(Ordering::Relaxed)))
            .filter(|(_, n)| *n > 0)
        {
            write_sample(
                out,
                "checklist_integration_edge_outbound_requests_total",
                &[
                    ("provider", provider.as_str()),
                    ("status_class", class.as_str()),
                ],
                n,
            );
        }
    }

    fn write_outbound_latency(&self, out: &mut String) {
        write_header(
            out,
            "checklist_integration_edge_outbound_request_duration_seconds",
            "Outbound provider HTTP request latency in seconds by bounded provider.",
            "histogram",
        );
        for provider in ProviderLabel::ALL
            .into_iter()
            .filter(|p| self.outbound[*p as usize].latency.count() > 0)
        {
            self.outbound[provider as usize].latency.write_series(
                out,
                "checklist_integration_edge_outbound_request_duration_seconds",
                &[("provider", provider.as_str())],
            );
        }
    }

    fn write_outbound_errors(&self, out: &mut String) {
        write_header(
            out,
            "checklist_integration_edge_outbound_rate_limited_total",
            "Outbound provider HTTP 429 rate-limit responses by bounded provider.",
            "counter",
        );
        for (provider, n) in ProviderLabel::ALL
            .into_iter()
            .map(|p| {
                (
                    p,
                    self.outbound[p as usize]
                        .rate_limited_429
                        .load(Ordering::Relaxed),
                )
            })
            .filter(|(_, n)| *n > 0)
        {
            write_sample(
                out,
                "checklist_integration_edge_outbound_rate_limited_total",
                &[("provider", provider.as_str())],
                n,
            );
        }
        write_header(
            out,
            "checklist_integration_edge_outbound_errors_total",
            "Outbound provider HTTP failures by bounded provider and reason.",
            "counter",
        );
        for provider in ProviderLabel::ALL {
            self.outbound[provider as usize].errors.write_nonzero(
                out,
                "checklist_integration_edge_outbound_errors_total",
                &[("provider", provider.as_str())],
                "reason",
                &EgressErrorReason::LABELS,
            );
        }
    }
}

impl Default for EdgeMetrics {
    fn default() -> Self {
        Self::new()
    }
}
