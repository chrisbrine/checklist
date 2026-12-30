//! Lock-free Prometheus metrics for `checklist-web-gateway` (`CL-1020`).

pub use crate::gateway_rules::{
    GATEWAY_SECURITY_HEADERS, GatewayCaller, GatewayRoute, OVERRIDE_HEADERS, SseLineBuffer,
    gateway_login_valid, map_upstream_failure_status, recognize_gateway_read_route,
    strip_session_cookie, valid_edge_secret_bytes, valid_gateway_bridge_addrs,
    valid_gateway_fixture_bridge, valid_gateway_object_config, valid_gateway_target_path,
    valid_last_event_id_usage, valid_upload_content_type, valid_upload_token,
};

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use crate::metrics::{
    BoundedCounterTable, HttpMethod, HttpMetrics, StatusClass, write_header, write_sample,
};

const GATEWAY_ROUTE_COUNT: usize = 12;
const GATEWAY_ROUTES: [&str; GATEWAY_ROUTE_COUNT] = [
    "session",
    "projects",
    "bootstrap",
    "scoped_read",
    "owner_read",
    "owner_write",
    "owner_upload",
    "media",
    "events",
    "ready",
    "refused",
    "other",
];

/// Bounded auth/CSRF/origin rejection reasons for the web gateway.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum GatewayRejection {
    EdgeAuth = 0,
    Origin = 1,
    Csrf = 2,
    Session = 3,
    FetchMeta = 4,
    Target = 5,
    Method = 6,
    Other = 7,
}

impl GatewayRejection {
    const COUNT: usize = 8;
    const LABELS: [&str; Self::COUNT] = [
        "edge_auth",
        "origin",
        "csrf",
        "session",
        "fetch_meta",
        "target",
        "method",
        "other",
    ];
}

/// Bounded upstream proxy error reasons for the web gateway.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(usize)]
pub enum GatewayUpstreamError {
    BadGateway = 0,
    Unavailable = 1,
    Timeout = 2,
    AuthRefused = 3,
    Other = 4,
}

impl GatewayUpstreamError {
    const COUNT: usize = 5;
    const LABELS: [&str; Self::COUNT] = [
        "bad_gateway",
        "unavailable",
        "timeout",
        "auth_refused",
        "other",
    ];
}

/// Fixed-cardinality Prometheus registry owned by one `checklist-web-gateway` instance.
pub struct GatewayMetrics {
    http: HttpMetrics<GATEWAY_ROUTE_COUNT>,
    rejections: BoundedCounterTable<{ GatewayRejection::COUNT }>,
    upstream_errors: BoundedCounterTable<{ GatewayUpstreamError::COUNT }>,
    active_streams: AtomicI64,
}

impl GatewayMetrics {
    pub const fn new() -> Self {
        Self {
            http: HttpMetrics::new(),
            rejections: BoundedCounterTable::new(),
            upstream_errors: BoundedCounterTable::new(),
            active_streams: AtomicI64::new(0),
        }
    }

    pub fn record_request(&self, route: &str, method: &str, status: u16, elapsed: Duration) {
        self.http.record(
            gateway_route_index(route),
            HttpMethod::from_name(method),
            StatusClass::from_status(status),
            elapsed,
        );
    }

    pub fn record_rejection(&self, reason: GatewayRejection) {
        self.rejections.inc(reason as usize);
    }

    pub fn record_upstream_error(&self, reason: GatewayUpstreamError) {
        self.upstream_errors.inc(reason as usize);
    }

    pub fn enter_stream(self: &Arc<Self>) -> GatewayStreamGuard {
        self.active_streams.fetch_add(1, Ordering::Relaxed);
        GatewayStreamGuard {
            metrics: Arc::clone(self),
        }
    }

    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(2048);
        self.http
            .write_prometheus(&mut out, "checklist_web_gateway", &GATEWAY_ROUTES);
        write_header(
            &mut out,
            "checklist_web_gateway_rejections_total",
            "Browser gateway admission, origin, CSRF, and auth rejections by bounded reason.",
            "counter",
        );
        self.rejections.write_nonzero(
            &mut out,
            "checklist_web_gateway_rejections_total",
            &[],
            "reason",
            &GatewayRejection::LABELS,
        );
        write_header(
            &mut out,
            "checklist_web_gateway_upstream_errors_total",
            "Browser gateway upstream proxy failures by bounded reason.",
            "counter",
        );
        self.upstream_errors.write_nonzero(
            &mut out,
            "checklist_web_gateway_upstream_errors_total",
            &[],
            "reason",
            &GatewayUpstreamError::LABELS,
        );
        write_header(
            &mut out,
            "checklist_web_gateway_active_streams",
            "Currently open browser SSE event streams.",
            "gauge",
        );
        write_sample(
            &mut out,
            "checklist_web_gateway_active_streams",
            &[],
            self.active_streams.load(Ordering::Relaxed).max(0),
        );
        out
    }
}

impl Default for GatewayMetrics {
    fn default() -> Self {
        Self::new()
    }
}

/// RAII guard tracking one active browser SSE stream in `GatewayMetrics`.
pub struct GatewayStreamGuard {
    metrics: Arc<GatewayMetrics>,
}

impl Drop for GatewayStreamGuard {
    fn drop(&mut self) {
        self.metrics.active_streams.fetch_sub(1, Ordering::Relaxed);
    }
}

fn gateway_route_index(route: &str) -> usize {
    match route {
        "session" => 0,
        "projects" => 1,
        "bootstrap" => 2,
        "scoped-read" | "scoped_read" => 3,
        "owner-read" | "owner_read" => 4,
        "owner-write" | "owner_write" => 5,
        "owner-upload" | "owner_upload" => 6,
        "media" => 7,
        "events" => 8,
        "ready" => 9,
        "refused" => 10,
        _ => 11,
    }
}

/// Classify a rejected owner mutation or upload response into a bounded rejection reason.
pub fn classify_owner_rejection(
    route: &str,
    caller: &str,
    status: u16,
) -> Option<GatewayRejection> {
    if !matches!(route, "owner-write" | "owner-upload") || !matches!(status, 401 | 403) {
        return None;
    }
    Some(if status == 401 {
        GatewayRejection::Session
    } else if caller == "owner" {
        GatewayRejection::Csrf
    } else {
        GatewayRejection::Origin
    })
}

/// Classify a rejected browser read request into a bounded rejection reason.
pub fn classify_read_rejection(
    is_get: bool,
    expected_origin: &str,
    origin: Option<&[u8]>,
    verified_origin: Option<&[u8]>,
    fetch_headers: [Option<&[u8]>; 3],
) -> GatewayRejection {
    if !is_get {
        return GatewayRejection::Method;
    }
    let expected = expected_origin.as_bytes();
    if origin.is_some_and(|v| v != expected) || verified_origin != Some(expected) {
        return GatewayRejection::Origin;
    }
    let want: [Option<&[u8]>; 3] = [Some(b"same-origin"), Some(b"cors"), Some(b"empty")];
    if fetch_headers != want {
        return GatewayRejection::FetchMeta;
    }
    GatewayRejection::Other
}

/// Validate one complete browser SSE wire frame before forwarding to the browser.
pub fn valid_browser_sse_frame(frame: &[u8]) -> bool {
    if !frame.ends_with(b"\n\n") && !frame.ends_with(b"\n\r\n") {
        return false;
    }
    let Ok(text) = std::str::from_utf8(frame) else {
        return false;
    };
    if text
        .bytes()
        .any(|byte| byte.is_ascii_control() && !matches!(byte, b'\n' | b'\r'))
    {
        return false;
    }
    if matches!(text, ": heartbeat\n\n" | ": heartbeat\r\n\r\n") {
        return true;
    }
    parse_browser_sse_event(text)
}

fn parse_browser_sse_event(text: &str) -> bool {
    let (mut event, mut id, mut data) = (None, None, None);
    for line in text.lines().take_while(|line| !line.is_empty()) {
        let Some((key, value)) = line.split_once(':') else {
            return false;
        };
        let value = value.strip_prefix(' ').unwrap_or(value);
        let slot = match key {
            "event" => &mut event,
            "id" => &mut id,
            "data" => &mut data,
            _ => return false,
        };
        if slot.replace(value).is_some() || value.contains('\r') {
            return false;
        }
    }
    browser_sse_fields_valid(event, id, data)
}

fn browser_sse_fields_valid(event: Option<&str>, id: Option<&str>, data: Option<&str>) -> bool {
    match (event, data) {
        (Some("change"), Some(data)) => {
            id.is_some_and(crate::protocol::cursor_valid)
                && crate::json_input::decode::<crate::protocol::dto::Change>(data.as_bytes())
                    .is_ok_and(|change| change.valid())
        }
        (Some("ready"), Some(data)) => {
            id.is_some_and(crate::protocol::cursor_valid) && data == "{}"
        }
        (Some("reset"), Some(data)) => {
            id.is_none()
                && matches!(
                    data,
                    r#"{"reason":"scope_or_window_changed"}"# | r#"{"reason":"CURSOR_RESET"}"#
                )
        }
        _ => false,
    }
}
