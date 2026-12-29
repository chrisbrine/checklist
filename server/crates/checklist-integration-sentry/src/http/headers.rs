//! Sentry `Link` cursor pagination, rate-limit header, and URL parsing helpers.

use reqwest::header::HeaderMap;
use time::{Duration, OffsetDateTime};

const DEFAULT_RATE_LIMIT_BACKOFF_SECS: i64 = 60;

/// Parse Sentry's `Link` header and return the next page cursor when `results="true"`.
///
/// Format: `<url>; rel="next"; results="true"; cursor="0:100:0"`
pub(crate) fn parse_next_cursor(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("link")?.to_str().ok()?;
    for entry in raw.split(',') {
        if let Some(cursor) = parse_next_link_entry(entry.trim()) {
            return Some(cursor);
        }
    }
    None
}

fn parse_next_link_entry(entry: &str) -> Option<String> {
    let mut parts = entry.split(';').map(str::trim);
    let url_part = parts.next()?.trim_start_matches('<').trim_end_matches('>');
    let mut is_next = false;
    let mut has_results = false;
    let mut cursor_param: Option<String> = None;
    for param in parts {
        let Some((key, val)) = param.split_once('=') else {
            continue;
        };
        let key = key.trim().to_ascii_lowercase();
        let val = val.trim().trim_matches('"');
        match key.as_str() {
            "rel" => is_next = val.eq_ignore_ascii_case("next"),
            "results" => has_results = val.eq_ignore_ascii_case("true"),
            "cursor" if !val.is_empty() => cursor_param = Some(val.to_owned()),
            _ => {}
        }
    }
    if !is_next || !has_results {
        return None;
    }
    cursor_param.or_else(|| extract_query_param(url_part, "cursor"))
}

fn extract_query_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1.split('#').next()?;
    for pair in query.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if k == name && !v.is_empty() {
            return Some(percent_decode(v));
        }
    }
    None
}

/// Extract the retry-after timestamp from Sentry `X-Sentry-Rate-Limit-Reset` or `Retry-After`.
pub(crate) fn parse_rate_limit_reset(
    headers: &HeaderMap,
    observed_at: OffsetDateTime,
) -> OffsetDateTime {
    if let Some(ts) = headers
        .get("x-sentry-rate-limit-reset")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_unix_epoch_seconds)
    {
        return ts;
    }
    if let Some(ts) = headers
        .get("retry-after")
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| parse_retry_after(raw, observed_at))
    {
        return ts;
    }
    observed_at + Duration::seconds(DEFAULT_RATE_LIMIT_BACKOFF_SECS)
}

fn parse_unix_epoch_seconds(raw: &str) -> Option<OffsetDateTime> {
    let trimmed = raw.trim();
    let secs = trimmed
        .parse::<i64>()
        .ok()
        .or_else(|| trimmed.parse::<f64>().ok().map(|f| f.ceil() as i64))?;
    OffsetDateTime::from_unix_timestamp(secs).ok()
}

fn parse_retry_after(raw: &str, observed_at: OffsetDateTime) -> Option<OffsetDateTime> {
    let trimmed = raw.trim();
    if let Ok(delta) = trimmed.parse::<i64>() {
        return Some(observed_at + Duration::seconds(delta.max(1)));
    }
    OffsetDateTime::parse(trimmed, &time::format_description::well_known::Rfc2822).ok()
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
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}
