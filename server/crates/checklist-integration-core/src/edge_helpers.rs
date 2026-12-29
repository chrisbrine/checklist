//! Pure rate-limit header time parsers and allowlisted audit-field sanitizers.
use crate::text::contains_raw_credential;
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc2822};

const MAX_BACKOFF_SECONDS: i64 = 24 * 60 * 60;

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

pub fn parse_reset_timestamp(raw: &str, now: OffsetDateTime) -> Option<OffsetDateTime> {
    let dt = OffsetDateTime::from_unix_timestamp(raw.trim().parse::<i64>().ok()?).ok()?;
    Some(clamp_future(dt, now))
}

pub fn max_time(cur: Option<OffsetDateTime>, cand: OffsetDateTime) -> Option<OffsetDateTime> {
    Some(cur.map_or(cand, |e| e.max(cand)))
}

fn parse_http_date(raw: &str) -> Option<OffsetDateTime> {
    OffsetDateTime::parse(raw, &Rfc2822).ok().or_else(|| {
        let norm = format!("{} +0000", raw.strip_suffix(" GMT")?);
        OffsetDateTime::parse(&norm, &Rfc2822).ok()
    })
}

fn clamp_future(dt: OffsetDateTime, now: OffsetDateTime) -> OffsetDateTime {
    dt.min(now + Duration::seconds(MAX_BACKOFF_SECONDS))
}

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
