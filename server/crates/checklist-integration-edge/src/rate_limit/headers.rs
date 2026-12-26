//! Parsing of `Retry-After` (delta-seconds and HTTP-date) and provider reset headers (§8.2).

use reqwest::header::{HeaderMap, RETRY_AFTER};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc2822};

const MAX_BACKOFF_SECONDS: i64 = 24 * 60 * 60;

/// Upstream response metadata inspected for rate-limit backoff headers.
#[derive(Clone, Copy, Debug)]
pub struct ResponseRateHeaders<'a> {
    pub status: u16,
    pub headers: &'a HeaderMap,
    pub reset_header_hint: Option<&'a str>,
}

/// Extract the latest rate-limit backoff deadline from upstream HTTP response headers.
pub fn extract_backoff_until(
    response: &ResponseRateHeaders<'_>,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let mut until = response
        .headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|raw| parse_retry_after(raw, now));
    if (response.status == 429 || remaining_is_zero(response.headers))
        && let Some(reset_until) =
            extract_reset_header_until(response.headers, response.reset_header_hint, now)
    {
        until = max_time(until, reset_until);
    }
    until
}

fn extract_reset_header_until(
    headers: &HeaderMap,
    reset_header_hint: Option<&str>,
    now: OffsetDateTime,
) -> Option<OffsetDateTime> {
    let mut until = None;
    for header_name in candidate_reset_headers(reset_header_hint) {
        let Some(value) = headers.get(header_name).and_then(|v| v.to_str().ok()) else {
            continue;
        };
        if let Some(parsed) = parse_reset_timestamp(value, now) {
            until = max_time(until, parsed);
        }
    }
    until
}

/// Parse an HTTP `Retry-After` value as either delta-seconds or an HTTP-date (RFC 9110).
pub fn parse_retry_after(raw: &str, now: OffsetDateTime) -> Option<OffsetDateTime> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(seconds) = trimmed.parse::<u64>() {
        let clamped = i64::try_from(seconds)
            .unwrap_or(MAX_BACKOFF_SECONDS)
            .min(MAX_BACKOFF_SECONDS);
        return Some(now + Duration::seconds(clamped));
    }
    parse_http_date(trimmed).map(|dt| clamp_future(dt, now))
}

/// Parse a Unix-epoch reset header (`X-RateLimit-Reset`, `X-Sentry-Rate-Limit-Reset`).
pub fn parse_reset_timestamp(raw: &str, now: OffsetDateTime) -> Option<OffsetDateTime> {
    let epoch = raw.trim().parse::<i64>().ok()?;
    let dt = OffsetDateTime::from_unix_timestamp(epoch).ok()?;
    Some(clamp_future(dt, now))
}

fn parse_http_date(raw: &str) -> Option<OffsetDateTime> {
    if let Ok(dt) = OffsetDateTime::parse(raw, &Rfc2822) {
        return Some(dt);
    }
    let prefix = raw.strip_suffix(" GMT")?;
    let normalized = format!("{prefix} +0000");
    OffsetDateTime::parse(&normalized, &Rfc2822).ok()
}

fn remaining_is_zero(headers: &HeaderMap) -> bool {
    ["x-ratelimit-remaining", "x-sentry-rate-limit-remaining"]
        .into_iter()
        .any(|name| {
            headers
                .get(name)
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

fn clamp_future(dt: OffsetDateTime, now: OffsetDateTime) -> OffsetDateTime {
    let max_dt = now + Duration::seconds(MAX_BACKOFF_SECONDS);
    if dt > max_dt { max_dt } else { dt }
}

fn max_time(current: Option<OffsetDateTime>, candidate: OffsetDateTime) -> Option<OffsetDateTime> {
    match current {
        Some(existing) if existing >= candidate => Some(existing),
        _ => Some(candidate),
    }
}
