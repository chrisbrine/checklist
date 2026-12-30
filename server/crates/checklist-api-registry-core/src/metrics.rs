//! Lock-free Prometheus metrics and HTTP tracing spans for `checklist-server` (`CL-1020`).

mod render;
#[cfg(test)]
mod tests;
pub use render::JemallocStats;

use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::{
    Router,
    extract::Request,
    middleware::{self, Next},
    response::Response,
};
use checklist_domain::metrics::{BoundedCounterTable, HttpMethod, HttpMetrics, StatusClass};
use tracing::Instrument as _;
use uuid::Uuid;

pub(super) const SERVER_ROUTE_COUNT: usize = 10;
pub(super) const SERVER_ROUTES: [&str; SERVER_ROUTE_COUNT] = [
    "read", "command", "mcp", "events", "objects", "auth", "browser", "health", "metrics", "other",
];

/// Fixed bounded route label for `checklist-server` HTTP metrics and tracing spans.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum ServerRoute {
    Read = 0,
    Command = 1,
    Mcp = 2,
    Events = 3,
    Objects = 4,
    Auth = 5,
    Browser = 6,
    Health = 7,
    Metrics = 8,
    Other = 9,
}

impl ServerRoute {
    pub const fn as_str(self) -> &'static str {
        SERVER_ROUTES[self as usize]
    }
}

/// Classify a raw request path into a fixed bounded route label (never echoing raw segments).
pub(crate) fn classify_server_route(path: &str) -> ServerRoute {
    classify_exact_route(path)
        .or_else(|| classify_prefix_route(path))
        .unwrap_or_else(|| classify_dynamic_route(path))
}

fn classify_exact_route(path: &str) -> Option<ServerRoute> {
    match path {
        "/health/live" | "/healthz" | "/health/ready" | "/readyz" => Some(ServerRoute::Health),
        "/metrics" => Some(ServerRoute::Metrics),
        "/mcp" => Some(ServerRoute::Mcp),
        "/v1/events" | "/v1/host/delivery-hints" => Some(ServerRoute::Events),
        _ => None,
    }
}

fn classify_prefix_route(path: &str) -> Option<ServerRoute> {
    const PREFIXES: [(&str, ServerRoute); 7] = [
        ("/profiling/", ServerRoute::Metrics),
        ("/v1/commands/", ServerRoute::Command),
        ("/v1/operations/", ServerRoute::Command),
        ("/v1/auth/", ServerRoute::Auth),
        ("/v1/host/", ServerRoute::Auth),
        ("/v1/web/", ServerRoute::Browser),
        ("/v1/browser/", ServerRoute::Browser),
    ];
    PREFIXES
        .iter()
        .find_map(|(prefix, route)| path.starts_with(prefix).then_some(*route))
}

fn classify_dynamic_route(path: &str) -> ServerRoute {
    if is_object_path(path) {
        ServerRoute::Objects
    } else if is_read_path(path) {
        ServerRoute::Read
    } else {
        ServerRoute::Other
    }
}

fn is_object_path(path: &str) -> bool {
    path.starts_with("/v1/objects/")
        || path.starts_with("/v1/backups/")
        || path.starts_with("/v1/exports/")
        || path.contains("/attachments")
        || path.contains("/uploads")
        || path.contains("/icon")
}

fn is_read_path(path: &str) -> bool {
    matches!(
        path,
        "/v1/service" | "/v1/orchestrator" | "/v1/projects" | "/v1/tickets"
    ) || path.starts_with("/v1/workspace/")
        || path.starts_with("/v1/projects/")
        || path.starts_with("/v1/queries/")
        || path.starts_with("/v1/agents")
        || path.starts_with("/v1/inbox")
        || path.starts_with("/v1/owner/")
}

/// Surface where a refusal code was returned.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum RefusalSurface {
    Mcp = 0,
    Command = 1,
}

impl RefusalSurface {
    pub(super) const ALL: [Self; 2] = [Self::Mcp, Self::Command];

    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Mcp => "mcp",
            Self::Command => "command",
        }
    }
}

pub(super) const REFUSAL_CODE_COUNT: usize = 48;
pub(super) const REFUSAL_CODES: [&str; REFUSAL_CODE_COUNT] = [
    "INVALID_INPUT",
    "FORBIDDEN",
    "UNAUTHORIZED",
    "NOT_FOUND",
    "CONFLICT",
    "STORE_UNAVAILABLE",
    "STORE_FENCED",
    "STORE_CONTINUITY_UNPROVED",
    "CLAIM_CONFLICT",
    "STALE_CLAIM",
    "CLAIM_RECOVERY_REQUIRED",
    "REVISION_CONFLICT",
    "REVISION_REQUIRED",
    "DEPENDENCY_UNSATISFIED",
    "SCOPE_CONFLICT",
    "PAYLOAD_TOO_LARGE",
    "RESULT_TOO_LARGE",
    "FILE_TOO_LARGE",
    "TOOL_UNAVAILABLE",
    "MCP_SESSIONS_BUSY",
    "OPERATION_WAIT_BUSY",
    "COMMAND_ADMISSION_REQUIRED",
    "COMMAND_RESULT_EXPIRED",
    "RECEIPT_UNAVAILABLE",
    "CURSOR_RESET",
    "PROJECTION_BUSY",
    "CAPABILITY_FORBIDDEN",
    "OWNER_PROOF_REFUSED",
    "HUMAN_CHANNEL_REQUIRED",
    "POLICY_DENIED",
    "POLICY_ACK_REQUIRED",
    "CHECKPOINT_REQUIRED",
    "EVIDENCE_STALE",
    "REVIEW_EVIDENCE_MISSING",
    "REVIEW_TARGET_MISMATCH",
    "BATCH_REVIEW_RETRY",
    "IDEMPOTENCY_CONFLICT",
    "OPERATION_INTERRUPTED",
    "EFFECT_REQUIRES_RECONCILIATION",
    "LEASE_LOST",
    "RATE_LIMITED",
    "INTEGRATION_CREDENTIAL_IN_MCP_ARG",
    "INTEGRATION_PROVIDER_UNAVAILABLE",
    "INTEGRATION_PROVIDER_UNKNOWN",
    "INTEGRATION_PROVIDER_DISABLED",
    "INTEGRATION_EDGE_UNAVAILABLE",
    "INTEGRATION_WEBHOOK_SIGNATURE_INVALID",
    "OTHER",
];

fn refusal_code_index(code: &str) -> usize {
    REFUSAL_CODES
        .iter()
        .position(|allowed| *allowed == code)
        .unwrap_or(REFUSAL_CODE_COUNT - 1)
}

/// Lock-free Prometheus metrics registry for `checklist-server`.
pub struct ServerMetrics {
    pub(super) http: HttpMetrics<SERVER_ROUTE_COUNT>,
    pub(super) refusals: [BoundedCounterTable<REFUSAL_CODE_COUNT>; 2],
    pub(super) sse_active: AtomicI64,
    pub(super) sse_events_sent: AtomicU64,
    pub(super) sse_lag: AtomicU64,
}

impl ServerMetrics {
    const fn new() -> Self {
        Self {
            http: HttpMetrics::new(),
            refusals: [const { BoundedCounterTable::new() }; 2],
            sse_active: AtomicI64::new(0),
            sse_events_sent: AtomicU64::new(0),
            sse_lag: AtomicU64::new(0),
        }
    }

    pub fn record_http(
        &self,
        route: ServerRoute,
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

    pub fn record_refusal(&self, surface: RefusalSurface, code: &str) {
        self.refusals[surface as usize].inc(refusal_code_index(code));
    }

    pub fn enter_sse_stream(&self) -> SseStreamGuard {
        self.sse_active.fetch_add(1, Ordering::Relaxed);
        SseStreamGuard { active: true }
    }

    pub fn record_sse_event_sent(&self) {
        self.sse_events_sent.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_sse_lag(&self) {
        self.sse_lag.fetch_add(1, Ordering::Relaxed);
    }
}

/// RAII guard decrementing `checklist_sse_active_streams` when a stream ends or drops.
pub struct SseStreamGuard {
    active: bool,
}

impl Drop for SseStreamGuard {
    fn drop(&mut self) {
        if self.active {
            SERVER_METRICS.sse_active.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

static SERVER_METRICS: ServerMetrics = ServerMetrics::new();

/// Create a bounded structured tracing span for one command HTTP dispatch.
pub fn command_span(method: &str) -> tracing::Span {
    let command = checklist_api_catalog::find_tool(method).map_or("unknown", |t| t.name);
    tracing::info_span!(
        target: "checklist_server::command",
        "command_dispatch",
        command,
        status = tracing::field::Empty,
    )
}

/// Access the process-wide `checklist-server` Prometheus metrics registry.
pub fn server_metrics() -> &'static ServerMetrics {
    &SERVER_METRICS
}

/// Wrap an Axum router with bounded HTTP request metrics and structured tracing spans.
pub fn http_observability_layer(router: Router) -> Router {
    router.layer(middleware::from_fn(observe_http_request))
}

async fn observe_http_request(request: Request, next: Next) -> Response {
    let started = Instant::now();
    let route = classify_server_route(request.uri().path());
    let method = HttpMethod::from_name(request.method().as_str());
    let request_id = Uuid::new_v4();
    let span = tracing::info_span!(
        target: "checklist_server::http",
        "http_request",
        request_id = %request_id,
        route = route.as_str(),
        method = method.as_str(),
        status = tracing::field::Empty,
    );
    let response = next.run(request).instrument(span.clone()).await;
    let status = response.status().as_u16();
    span.record("status", status);
    SERVER_METRICS.record_http(route, method, status, started.elapsed());
    response
}
