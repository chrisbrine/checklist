//! Parsing of `Retry-After` (delta-seconds and HTTP-date) and provider reset headers (§8.2).

use checklist_integration_core::edge_helpers::max_time;
pub use checklist_integration_core::edge_helpers::{parse_reset_timestamp, parse_retry_after};
use reqwest::header::{HeaderMap, RETRY_AFTER};
use time::OffsetDateTime;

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
