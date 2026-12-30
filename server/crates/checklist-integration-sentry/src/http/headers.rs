//! Sentry `Link` cursor pagination, rate-limit header, and URL parsing helpers.

use checklist_integration_core::ProviderHttp;
use reqwest::header::HeaderMap;
use time::{Duration, OffsetDateTime};

const DEFAULT_RATE_LIMIT_BACKOFF_SECS: i64 = 60;

/// Parse Sentry's `Link` header and return the next page cursor when `results="true"`.
pub(crate) fn parse_next_cursor(headers: &HeaderMap) -> Option<String> {
    headers
        .get("link")
        .and_then(|v| v.to_str().ok())
        .and_then(ProviderHttp::parse_sentry_next_cursor)
}

/// Extract the retry-after timestamp from Sentry `X-Sentry-Rate-Limit-Reset` or `Retry-After`.
pub(crate) fn parse_rate_limit_reset(
    headers: &HeaderMap,
    observed_at: OffsetDateTime,
) -> OffsetDateTime {
    let reset = headers
        .get("x-sentry-rate-limit-reset")
        .and_then(|v| v.to_str().ok());
    let retry_after = headers.get("retry-after").and_then(|v| v.to_str().ok());
    // Sentry prefers X-Sentry-Rate-Limit-Reset over Retry-After.
    ProviderHttp::parse_retry_after(None, reset, observed_at)
        .or_else(|| ProviderHttp::parse_retry_after(retry_after, None, observed_at))
        .unwrap_or_else(|| observed_at + Duration::seconds(DEFAULT_RATE_LIMIT_BACKOFF_SECS))
}

/// Extract lowercase hostname (without port) from an `http://` or `https://` URL using `reqwest::Url`.
pub(crate) fn extract_url_host(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "https" | "http")
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return None;
    }
    parsed.host_str().map(str::to_ascii_lowercase)
}

/// Extract `(lowercase_host, effective_port)` and `/path?query` using `reqwest::Url`.
pub(crate) fn parse_url_origin_and_path(url: &reqwest::Url) -> Option<(String, u16, String)> {
    if !matches!(url.scheme(), "https" | "http")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let port = url.port_or_known_default()?;
    let path_and_query = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    Some((host, port, path_and_query))
}

/// Encode a query parameter value using RFC 3986 percent-encoding.
pub(crate) fn percent_encode(input: &str) -> String {
    ProviderHttp::percent_encode(input)
}
