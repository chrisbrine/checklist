//! Pure admission enums and config validation predicates shared by `checklist-web-gateway`.

use std::net::IpAddr;

use crate::protocol::{ReadKind, ReadPath, TARGET_BYTES};

const MAX_UPLOAD_TOKEN_BYTES: usize = 2048;

/// Header names disallowed on gateway requests to prevent method/framing smuggling.
pub const OVERRIDE_HEADERS: [&str; 6] = [
    "x-http-method-override",
    "x-http-method",
    "x-method-override",
    "method-override",
    "transfer-encoding",
    "upgrade",
];

/// Closed browser-gateway read route classification.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GatewayRoute {
    Session,
    Projects,
    Bootstrap,
    Read(ReadKind),
    OwnerRead,
    Events,
}

impl GatewayRoute {
    pub const fn kind(self) -> Option<ReadKind> {
        match self {
            Self::Session | Self::Bootstrap => Some(ReadKind::Bootstrap),
            Self::Projects => Some(ReadKind::Projects),
            Self::Events => Some(ReadKind::Events),
            Self::Read(kind) => Some(kind),
            Self::OwnerRead => None,
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Session => "session",
            Self::Projects => "projects",
            Self::Bootstrap => "bootstrap",
            Self::Read(_) => "scoped-read",
            Self::OwnerRead => "owner-read",
            Self::Events => "events",
        }
    }

    /// The probe identity may only sign in, list projects and read one ticket
    /// page and one Epic page: the fixed diagnostic reads of CL-692.
    pub const fn probe_allowed(self) -> bool {
        matches!(
            self,
            Self::Session
                | Self::Bootstrap
                | Self::Projects
                | Self::Read(ReadKind::Tickets | ReadKind::Epics)
        )
    }
}

/// Who the edge verified: the configured owner login or the separate probe login.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GatewayCaller {
    Owner,
    Probe,
}

impl GatewayCaller {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Probe => "probe",
        }
    }
}

/// Validate a relative HTTP request target path and total length for browser gateway admission.
pub fn valid_gateway_target_path(
    path: &str,
    target_len: usize,
    extra_percent_allowed: impl FnOnce(&str) -> bool,
) -> bool {
    target_len <= TARGET_BYTES
        && !path.contains('\\')
        && (!path.contains('%')
            || ReadPath::recognize(path).is_some()
            || path.starts_with("/v1/web/projects/")
            || extra_percent_allowed(path))
        && (path == "/"
            || path
                .split('/')
                .skip(1)
                .all(|s| !matches!(s, "" | "." | "..")))
}

pub fn valid_upload_token(token: &str) -> bool {
    (1..=MAX_UPLOAD_TOKEN_BYTES).contains(&token.len())
        && token.bytes().all(|b| b.is_ascii_graphic())
}

pub fn valid_upload_content_type(ct: &str) -> bool {
    (1..=256).contains(&ct.len()) && ct.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn gateway_bridge_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(v4) if v4.is_private())
}

/// Validate production private bridge socket addresses for `checklist-web-gateway`.
pub fn valid_gateway_bridge_addrs(
    listen_ip: IpAddr,
    listen_port: u16,
    caddy_peer_ip: IpAddr,
    api_ip: IpAddr,
    api_port: u16,
) -> bool {
    gateway_bridge_ip(listen_ip)
        && gateway_bridge_ip(caddy_peer_ip)
        && gateway_bridge_ip(api_ip)
        && caddy_peer_ip != listen_ip
        && listen_port != 0
        && api_port == 8443
}

/// Validate loopback fixture bridge socket addresses for `checklist-web-gateway`.
pub fn valid_gateway_fixture_bridge(
    addrs: [IpAddr; 3],
    listen_port: u16,
    api_port: u16,
    object_addr: Option<(IpAddr, u16)>,
) -> bool {
    addrs
        .iter()
        .all(|ip| matches!(ip, IpAddr::V4(v4) if v4.is_loopback()))
        && addrs[0] != addrs[1]
        && addrs[0] != addrs[2]
        && addrs[1] != addrs[2]
        && listen_port != 0
        && api_port != 0
        && object_addr.is_none_or(|(ip, port)| {
            matches!(ip, IpAddr::V4(v4) if v4.is_loopback()) && port == 9443 && !addrs.contains(&ip)
        })
}

/// Validate optional object-transfer config tuple for `checklist-web-gateway`.
pub fn valid_gateway_object_config(
    addr: Option<(IpAddr, u16)>,
    authority: Option<&str>,
    expected_authority: &str,
    has_ca: bool,
    spool_abs: Option<bool>,
    fixture_loopback: bool,
) -> Result<bool, &'static str> {
    match (addr, authority, has_ca, spool_abs) {
        (None, None, false, None) => Ok(false),
        (Some((ip, 9443)), Some(auth), true, Some(true))
            if auth == expected_authority
                && (if fixture_loopback {
                    matches!(ip, IpAddr::V4(v4) if v4.is_loopback())
                } else {
                    gateway_bridge_ip(ip)
                }) =>
        {
            Ok(true)
        }
        _ => Err("invalid object transfer configuration"),
    }
}

/// Security response headers attached to every gateway HTTP reply.
pub const GATEWAY_SECURITY_HEADERS: [(&str, &str); 5] = [
    ("cache-control", "no-store"),
    ("x-content-type-options", "nosniff"),
    ("referrer-policy", "no-referrer"),
    ("cross-origin-resource-policy", "same-origin"),
    ("x-frame-options", "DENY"),
];

/// Map an upstream API HTTP status into `(client_status, revoke_session)`.
pub const fn map_upstream_failure_status(status: u16) -> (u16, bool) {
    match status {
        401 | 403 => (status, true),
        404 | 409 | 429 => (status, false),
        500..=599 => (503, false),
        _ => (502, false),
    }
}

/// Bounded line-by-line SSE frame accumulator (max 8 KiB per event frame).
#[derive(Default)]
pub struct SseLineBuffer {
    frame: Vec<u8>,
    line_start: usize,
}

impl SseLineBuffer {
    const MAX_FRAME: usize = 8 * 1024;

    pub fn is_empty(&self) -> bool {
        self.frame.is_empty()
    }

    /// Consume up to the next newline from `chunk`, returning `(consumed, frame_complete)` or `None` on overflow.
    pub fn consume_line(&mut self, chunk: &[u8]) -> Option<(usize, bool)> {
        let end = chunk
            .iter()
            .position(|&byte| byte == b'\n')
            .map_or(chunk.len(), |i| i + 1);
        if end > Self::MAX_FRAME - self.frame.len() {
            return None;
        }
        self.frame.extend_from_slice(&chunk[..end]);
        let done = end != 0 && self.frame.last() == Some(&b'\n') && self.finish_line();
        Some((end, done))
    }

    pub fn take_validated(&mut self) -> Option<Vec<u8>> {
        let frame = std::mem::take(&mut self.frame);
        self.line_start = 0;
        crate::gateway_metrics::valid_browser_sse_frame(&frame).then_some(frame)
    }

    fn finish_line(&mut self) -> bool {
        let line = &self.frame[self.line_start..];
        self.line_start = self.frame.len();
        matches!(line, b"\n" | b"\r\n")
    }
}

pub fn gateway_login_valid(login: &str) -> bool {
    (1..=128).contains(&login.len())
        && login
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b',')
}

pub fn valid_edge_secret_bytes(raw: &[u8]) -> Option<Vec<u8>> {
    let token = raw.strip_suffix(b"\n").unwrap_or(raw);
    let ok = (32..=256).contains(&token.len())
        && token
            .iter()
            .all(|byte| byte.is_ascii_graphic() && *byte != b',');
    ok.then(|| token.to_vec())
}

/// Parse `__Host-checklist-session=<token>` header value (caller verifies token decoding).
pub fn strip_session_cookie<'a>(header: &'a str, cookie_name: &str) -> Option<&'a str> {
    header.strip_prefix(cookie_name)?.strip_prefix('=')
}

/// Validate `Last-Event-ID` header usage on browser read routes.
pub fn valid_last_event_id_usage(is_events_route: bool, query_empty: bool, cursor: &str) -> bool {
    is_events_route && query_empty && crate::protocol::cursor_valid(cursor)
}

/// Classify a gateway GET path into a closed `GatewayRoute` or reject with 403/404 status.
pub fn recognize_gateway_read_route(
    is_get: bool,
    path: &str,
    owner_read: bool,
) -> Result<GatewayRoute, u16> {
    if !is_get || path == "/mcp" || path.starts_with("/v1/auth/") {
        return Err(403);
    }
    match path {
        "/v1/web/session" => Ok(GatewayRoute::Session),
        "/v1/projects" => Ok(GatewayRoute::Projects),
        "/v1/workspace/bootstrap" => Ok(GatewayRoute::Bootstrap),
        "/v1/events" => Ok(GatewayRoute::Events),
        _ if owner_read => Ok(GatewayRoute::OwnerRead),
        _ => ReadPath::recognize(path)
            .map(|read| GatewayRoute::Read(read.kind))
            .ok_or(404),
    }
}
