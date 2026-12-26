//! Bounded redirect policy: max 3 hops, HTTPS-only, cross-host credential stripping (§8.2).

use reqwest::{
    Method, StatusCode, Url,
    header::{CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderName, LOCATION, TRANSFER_ENCODING},
};

use crate::error::EgressError;

/// Maximum number of HTTP redirects permitted per outbound request (§8.2).
pub const MAX_REDIRECT_HOPS: usize = 3;

/// True for HTTP redirect status codes that carry a `Location` hop.
pub(super) fn is_redirect_status(status: StatusCode) -> bool {
    matches!(
        status,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

/// Resolve the `Location` header relative to `current_url`, rejecting missing/malformed targets.
pub(super) fn resolve_redirect_url(
    current_url: &Url,
    headers: &HeaderMap,
) -> Result<Url, EgressError> {
    let raw = headers
        .get(LOCATION)
        .ok_or(EgressError::InvalidRedirect)?
        .to_str()
        .map_err(|_| EgressError::InvalidRedirect)?;
    if raw.trim().is_empty() || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err(EgressError::InvalidRedirect);
    }
    current_url
        .join(raw)
        .map_err(|_| EgressError::InvalidRedirect)
}

/// Host and effective TCP port pair for origin comparison across redirect hops.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct HostPort<'a> {
    pub(super) host: &'a str,
    pub(super) port: u16,
}

/// Update method, body and headers for a redirect hop.
///
/// Strips `Authorization`, `Proxy-Authorization`, `Cookie`, `PRIVATE-TOKEN` and `X-Auth-Token`
/// whenever the redirect changes host or port (§8.2).
pub(super) fn apply_redirect_hop(
    current: HostPort<'_>,
    next: HostPort<'_>,
    status: StatusCode,
    hop: &mut RedirectHopState,
) {
    let host_changed = !current.host.eq_ignore_ascii_case(next.host) || current.port != next.port;
    if host_changed {
        strip_credential_headers(&mut hop.headers);
    }
    if matches!(
        status,
        StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER
    ) && !matches!(hop.method, Method::GET | Method::HEAD)
    {
        hop.method = Method::GET;
        hop.body = None;
        hop.headers.remove(CONTENT_LENGTH);
        hop.headers.remove(CONTENT_TYPE);
        hop.headers.remove(TRANSFER_ENCODING);
    }
}

/// Mutable request state carried across redirect hops.
pub(super) struct RedirectHopState {
    pub(super) method: Method,
    pub(super) headers: HeaderMap,
    pub(super) body: Option<Vec<u8>>,
}

/// Remove all credential/session headers before crossing to a different host.
pub(super) fn strip_credential_headers(headers: &mut HeaderMap) {
    let to_remove: Vec<HeaderName> = headers
        .keys()
        .filter(|name| is_credential_header(name.as_str()))
        .cloned()
        .collect();
    for name in to_remove {
        headers.remove(name);
    }
}

fn is_credential_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "x-auth-token"
            | "private-token"
            | "x-api-key"
    )
}
