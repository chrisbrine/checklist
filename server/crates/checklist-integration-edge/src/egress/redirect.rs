//! Bounded redirect policy: max 3 hops, HTTPS-only, cross-host credential stripping (§8.2).
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, LOCATION, TRANSFER_ENCODING};
use reqwest::{Method, StatusCode as S, Url};

use crate::error::EgressError;

pub const MAX_REDIRECT_HOPS: usize = 3;
pub(super) fn is_redirect_status(s: S) -> bool {
    matches!(s.as_u16(), 301 | 302 | 303 | 307 | 308)
}
pub(super) fn resolve_redirect_url(current: &Url, headers: &HeaderMap) -> Result<Url, EgressError> {
    let raw = headers
        .get(LOCATION)
        .and_then(|v| v.to_str().ok())
        .ok_or(EgressError::InvalidRedirect)?;
    if raw.trim().is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(EgressError::InvalidRedirect);
    }
    current.join(raw).map_err(|_| EgressError::InvalidRedirect)
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct HostPort<'a> {
    pub(super) host: &'a str,
    pub(super) port: u16,
}
pub(super) struct RedirectHopState {
    pub(super) method: Method,
    pub(super) headers: HeaderMap,
    pub(super) body: Option<Vec<u8>>,
}
pub(super) fn apply_redirect_hop(
    cur: HostPort<'_>,
    next: HostPort<'_>,
    status: S,
    hop: &mut RedirectHopState,
) {
    if !cur.host.eq_ignore_ascii_case(next.host) || cur.port != next.port {
        strip_credential_headers(&mut hop.headers);
    }
    let to_get = matches!(status, S::MOVED_PERMANENTLY | S::FOUND | S::SEE_OTHER);
    if to_get && !matches!(hop.method, Method::GET | Method::HEAD) {
        (hop.method, hop.body) = (Method::GET, None);
        for h in [CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING] {
            hop.headers.remove(h);
        }
    }
}
pub(super) fn strip_credential_headers(headers: &mut HeaderMap) {
    for name in [
        "authorization",
        "proxy-authorization",
        "cookie",
        "x-auth-token",
        "private-token",
        "x-api-key",
    ] {
        headers.remove(name);
    }
}
