//! Shared private bridge HTTP builder, URL/CA/rate-limit parsing, redirect & IP-CIDR helpers.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use checklist_integration_core::edge_helpers::{
    max_time, parse_reset_timestamp, parse_retry_after,
};
use reqwest::header::{
    CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, LOCATION, RETRY_AFTER, TRANSFER_ENCODING,
};
use reqwest::{Certificate, Client, ClientBuilder, Method, StatusCode as S, Url, redirect::Policy};
use time::OffsetDateTime;
use zeroize::Zeroize;

use crate::error::{EdgeClientError, EgressError};
use crate::protocol::{EdgeErrorBody, EdgeErrorEnvelope};

pub const MAX_REDIRECT_HOPS: usize = 3;

pub fn parse_internal_url(raw: &str, allow_query: bool) -> Option<Url> {
    let url = Url::parse(raw).ok()?;
    let loopback = url.host_str().is_some_and(|h| {
        h.trim_matches(['[', ']'])
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    });
    let scheme_ok = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    if !scheme_ok
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || (!allow_query && url.query().is_some())
        || url.fragment().is_some()
    {
        return None;
    }
    Some(url)
}

pub fn parse_ca_pem_bundle(pem: &[u8]) -> Option<Vec<Certificate>> {
    let certs = Certificate::from_pem_bundle(pem).ok()?;
    (!certs.is_empty()).then_some(certs)
}

pub fn base_http_client_builder(connect_timeout: Duration) -> ClientBuilder {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .retry(reqwest::retry::never())
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .connect_timeout(connect_timeout)
}

pub fn simple_edge_error(code: &str, msg: &str, cid: &str) -> EdgeErrorBody {
    EdgeErrorBody {
        code: code.to_owned(),
        reason_code: None,
        missing_permissions: Vec::new(),
        retry_after_at: None,
        message: msg.to_owned(),
        correlation_id: cid.to_owned(),
    }
}

pub fn parse_edge_refusal(status: u16, bytes: &[u8]) -> EdgeClientError {
    let err = serde_json::from_slice::<EdgeErrorEnvelope>(bytes)
        .map(|env| env.error)
        .unwrap_or_else(|_| simple_edge_error("EDGE_REFUSED", "edge refused request", ""));
    EdgeClientError::EdgeRefused {
        status,
        code: err.code,
        reason_code: err.reason_code,
        missing_permissions: err.missing_permissions,
        retry_after_at: err.retry_after_at,
        message: err.message,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ResponseRateHeaders<'a> {
    pub status: u16,
    pub headers: &'a HeaderMap,
    pub reset_header_hint: Option<&'a str>,
}

pub fn extract_backoff_until(
    r: &ResponseRateHeaders<'_>,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let mut until = r
        .headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| parse_retry_after(raw, now));
    if (r.status == 429 || remaining_is_zero(r.headers))
        && let Some(reset) = extract_reset_header_until(r.headers, r.reset_header_hint, now)
    {
        until = max_time(until, reset);
    }
    until
}

fn extract_reset_header_until(
    headers: &HeaderMap,
    hint: Option<&str>,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let mut until = None;
    for name in candidate_reset_headers(hint) {
        if let Some(val) = headers.get(name).and_then(|v| v.to_str().ok())
            && let Some(parsed) = parse_reset_timestamp(val, now)
        {
            until = max_time(until, parsed);
        }
    }
    until
}

fn remaining_is_zero(headers: &HeaderMap) -> bool {
    ["x-ratelimit-remaining", "x-sentry-rate-limit-remaining"]
        .into_iter()
        .any(|n| {
            headers
                .get(n)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.trim() == "0")
        })
}

fn candidate_reset_headers(hint: Option<&str>) -> Vec<&str> {
    let mut list = vec!["x-ratelimit-reset", "x-sentry-rate-limit-reset"];
    if let Some(custom) = hint
        && !list.iter().any(|h| h.eq_ignore_ascii_case(custom))
    {
        list.push(custom);
    }
    list
}

pub fn is_redirect_status(s: S) -> bool {
    matches!(s.as_u16(), 301 | 302 | 303 | 307 | 308)
}

pub fn resolve_redirect_url(current: &Url, headers: &HeaderMap) -> Result<Url, EgressError> {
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
pub struct HostPort<'a> {
    pub host: &'a str,
    pub port: u16,
}

pub struct RedirectHopState {
    pub method: Method,
    pub headers: HeaderMap,
    pub body: Option<Vec<u8>>,
}

impl Drop for RedirectHopState {
    fn drop(&mut self) {
        if let Some(body) = &mut self.body {
            body.zeroize();
        }
    }
}

pub fn apply_redirect_hop(
    cur: HostPort<'_>,
    next: HostPort<'_>,
    status: S,
    hop: &mut RedirectHopState,
) {
    if !cur.host.eq_ignore_ascii_case(next.host) || cur.port != next.port {
        for name in [
            "authorization",
            "proxy-authorization",
            "cookie",
            "x-auth-token",
            "private-token",
            "x-api-key",
        ] {
            hop.headers.remove(name);
        }
    }
    let to_get = matches!(status, S::MOVED_PERMANENTLY | S::FOUND | S::SEE_OTHER);
    if to_get && !matches!(hop.method, Method::GET | Method::HEAD) {
        if let Some(body) = &mut hop.body {
            body.zeroize();
        }
        (hop.method, hop.body) = (Method::GET, None);
        for h in [CONTENT_LENGTH, CONTENT_TYPE, TRANSFER_ENCODING] {
            hop.headers.remove(h);
        }
    }
}

pub fn is_disallowed_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_disallowed_ipv4(v4),
        IpAddr::V6(v6) => is_disallowed_ipv6(v6),
    }
}

const DISALLOWED_V4_CIDRS: &[([u8; 4], u8)] = &[
    ([0, 0, 0, 0], 8),
    ([10, 0, 0, 0], 8),
    ([100, 64, 0, 0], 10),
    ([127, 0, 0, 0], 8),
    ([169, 254, 0, 0], 16),
    ([172, 16, 0, 0], 12),
    ([192, 0, 0, 0], 24),
    ([192, 0, 2, 0], 24),
    ([192, 88, 99, 0], 24),
    ([192, 168, 0, 0], 16),
    ([198, 18, 0, 0], 15),
    ([198, 51, 100, 0], 24),
    ([203, 0, 113, 0], 24),
    ([224, 0, 0, 0], 4),
    ([240, 0, 0, 0], 4),
];
const DISALLOWED_V6_CIDRS: &[([u16; 8], u8)] = &[
    ([0, 0, 0, 0, 0, 0, 0, 0], 96),
    ([0, 0, 0, 0, 0, 0xffff, 0, 0], 96),
    ([0, 0, 0, 0, 0xffff, 0, 0, 0], 96),
    ([0x0064, 0xff9b, 0, 0, 0, 0, 0, 0], 96),
    ([0x0064, 0xff9b, 1, 0, 0, 0, 0, 0], 48),
    ([0x0100, 0, 0, 0, 0, 0, 0, 0], 64),
    ([0x2001, 0x0000, 0, 0, 0, 0, 0, 0], 32),
    ([0x2001, 0x0002, 0, 0, 0, 0, 0, 0], 48),
    ([0x2001, 0x0010, 0, 0, 0, 0, 0, 0], 28),
    ([0x2001, 0x0020, 0, 0, 0, 0, 0, 0], 28),
    ([0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32),
    ([0x2002, 0, 0, 0, 0, 0, 0, 0], 16),
    ([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20),
    ([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7),
    ([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10),
    ([0xfec0, 0, 0, 0, 0, 0, 0, 0], 10),
    ([0xff00, 0, 0, 0, 0, 0, 0, 0], 8),
];

fn is_disallowed_ipv4(v4: Ipv4Addr) -> bool {
    let bits = u32::from(v4);
    DISALLOWED_V4_CIDRS
        .iter()
        .any(|&(oct, p)| (bits & (!0u32 << (32 - p))) == u32::from_be_bytes(oct))
}

fn is_disallowed_ipv6(v6: Ipv6Addr) -> bool {
    let bits = u128::from(v6);
    DISALLOWED_V6_CIDRS
        .iter()
        .any(|&(seg, p)| (bits & (!0u128 << (128 - p))) == u128::from(Ipv6Addr::from(seg)))
}
