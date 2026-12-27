//! Pure rate-limit header time parsers and allowlisted audit-field sanitizers shared with `checklist-integration-edge`.

use time::{Duration, OffsetDateTime, format_description::well_known::Rfc2822};

use crate::text::contains_raw_credential;

const MAX_BACKOFF_SECONDS: i64 = 24 * 60 * 60;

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

/// Return the later of an optional current deadline and a newly observed candidate.
pub fn max_time(
    current: Option<OffsetDateTime>,
    candidate: OffsetDateTime,
) -> Option<OffsetDateTime> {
    match current {
        Some(existing) if existing >= candidate => Some(existing),
        _ => Some(candidate),
    }
}

fn parse_http_date(raw: &str) -> Option<OffsetDateTime> {
    if let Ok(dt) = OffsetDateTime::parse(raw, &Rfc2822) {
        return Some(dt);
    }
    let prefix = raw.strip_suffix(" GMT")?;
    let normalized = format!("{prefix} +0000");
    OffsetDateTime::parse(&normalized, &Rfc2822).ok()
}

fn clamp_future(dt: OffsetDateTime, now: OffsetDateTime) -> OffsetDateTime {
    let max_dt = now + Duration::seconds(MAX_BACKOFF_SECONDS);
    if dt > max_dt { max_dt } else { dt }
}

/// Sanitize a provider ID so untrusted/secret-bearing strings never reach logs.
pub fn sanitize_provider_id(raw: &str) -> &str {
    if raw.is_empty() || raw == "none" {
        return "none";
    }
    let ok = raw.len() <= 64
        && raw
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && raw
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'-'));
    if ok { raw } else { "invalid" }
}

/// Sanitize a correlation ID to a bounded safe ASCII token (never secrets or URLs).
pub fn sanitize_correlation_id(raw: &str) -> &str {
    if raw.is_empty() {
        return "none";
    }
    let ok = raw.len() <= 64
        && !contains_raw_credential(raw)
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if ok { raw } else { "invalid" }
}
