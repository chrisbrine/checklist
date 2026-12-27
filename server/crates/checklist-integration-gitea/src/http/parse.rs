//! HTTP status/error mapping, rate-limit backoff parsing, pagination and URL helpers.

use checklist_integration_core::SourceError;
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use time::format_description::well_known::Rfc2822;
use time::{Duration, OffsetDateTime};

use crate::http::MissingPolicy;
use crate::wire::GiteaErrorBody;

pub(super) fn classify_status_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    now: OffsetDateTime,
    missing: &MissingPolicy,
) -> SourceError {
    let detail = parse_error_detail(body, status);
    match status {
        StatusCode::UNAUTHORIZED => classify_unauthorized(detail),
        StatusCode::FORBIDDEN => classify_forbidden(headers, detail, now, missing),
        StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited {
            retry_after_at: extract_retry_after(headers, now),
            message: detail,
        },
        StatusCode::NOT_FOUND | StatusCode::GONE => classify_missing(missing, detail),
        _ => SourceError::ProviderUnreachable {
            status: Some(status.as_u16()),
            message: detail,
        },
    }
}

fn classify_unauthorized(detail: String) -> SourceError {
    if detail.to_ascii_lowercase().contains("expired") {
        SourceError::CredentialExpired {
            expired_at: None,
            message: detail,
        }
    } else {
        SourceError::CredentialRejected { message: detail }
    }
}

fn classify_forbidden(
    headers: &HeaderMap,
    detail: String,
    now: OffsetDateTime,
    missing: &MissingPolicy,
) -> SourceError {
    let lower = detail.to_ascii_lowercase();
    let zero_remaining = read_header(headers, "x-ratelimit-remaining") == Some("0");
    if zero_remaining || headers.contains_key("retry-after") || lower.contains("rate limit") {
        return SourceError::RateLimited {
            retry_after_at: extract_retry_after(headers, now),
            message: detail,
        };
    }
    let scopes = detect_missing_gitea_scopes(headers, &lower);
    if !scopes.is_empty() || lower.contains("scope") || lower.contains("permission") {
        let missing_permissions = if scopes.is_empty() {
            vec!["read:repository".to_owned(), "write:issue".to_owned()]
        } else {
            scopes
        };
        return SourceError::PermissionMissing {
            missing_permissions,
            message: detail,
        };
    }
    match missing {
        MissingPolicy::Scope(scope) => SourceError::ScopeNotFound {
            scope: scope.clone(),
            message: detail,
        },
        _ => SourceError::PermissionMissing {
            missing_permissions: vec!["write:issue".to_owned()],
            message: detail,
        },
    }
}

fn classify_missing(missing: &MissingPolicy, detail: String) -> SourceError {
    match missing {
        MissingPolicy::Item(id) => SourceError::ItemDeletedOrTransferred {
            external_id: id.clone(),
            message: detail,
        },
        MissingPolicy::Scope(scope) => SourceError::ScopeNotFound {
            scope: scope.clone(),
            message: detail,
        },
        MissingPolicy::Optional => SourceError::ProviderUnreachable {
            status: Some(404),
            message: detail,
        },
    }
}

fn parse_error_detail(body: &[u8], status: StatusCode) -> String {
    serde_json::from_slice::<GiteaErrorBody>(body)
        .ok()
        .and_then(|parsed| parsed.message)
        .filter(|msg| !msg.trim().is_empty())
        .unwrap_or_else(|| format!("Gitea API returned HTTP {}", status.as_u16()))
}

fn detect_missing_gitea_scopes(headers: &HeaderMap, lower_detail: &str) -> Vec<String> {
    let mut missing = Vec::new();
    if let Some(accepted) = read_header(headers, "x-accepted-oauth-scopes") {
        collect_accepted_scopes(accepted, &mut missing);
    }
    if let Some(required_list) = extract_required_bracket_scopes(lower_detail) {
        for raw in required_list.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
            push_normalized_scope(raw.trim(), &mut missing);
        }
        return missing;
    }
    // Never treat the caller's granted `token scope=...` suffix as missing permissions.
    let head = lower_detail
        .split("token scope")
        .next()
        .unwrap_or(lower_detail);
    if head.contains("read:repository") || head.contains("write:repository") {
        push_normalized_scope("read:repository", &mut missing);
    }
    if head.contains("write:issue") || head.contains("read:issue") {
        push_normalized_scope("write:issue", &mut missing);
    }
    missing
}

fn extract_required_bracket_scopes(lower_detail: &str) -> Option<&str> {
    let after = lower_detail.split_once("required=[")?.1;
    let end = after.find(']')?;
    Some(&after[..end])
}

fn push_normalized_scope(raw: &str, missing: &mut Vec<String>) {
    if raw.is_empty() {
        return;
    }
    let normalized = match raw {
        "read:issue" | "write:issue" => "write:issue",
        "read:repository" | "write:repository" => "read:repository",
        other => other,
    };
    if !missing.iter().any(|s| s == normalized) {
        missing.push(normalized.to_owned());
    }
}

fn collect_accepted_scopes(accepted: &str, missing: &mut Vec<String>) {
    for raw in accepted.split(',') {
        let scope = raw.trim().to_ascii_lowercase();
        if !scope.is_empty() && !missing.contains(&scope) {
            missing.push(scope);
        }
    }
}

fn extract_retry_after(headers: &HeaderMap, now: OffsetDateTime) -> Option<OffsetDateTime> {
    if let Some(val) = read_header(headers, "retry-after") {
        let trimmed = val.trim();
        if let Ok(secs) = trimmed.parse::<i64>() {
            return Some(now + Duration::seconds(secs.max(1)));
        }
        if let Ok(dt) = OffsetDateTime::parse(trimmed, &Rfc2822) {
            return Some(dt);
        }
    }
    let reset = read_header(headers, "x-ratelimit-reset")?.trim();
    let unix_ts = reset.parse::<i64>().ok()?;
    OffsetDateTime::from_unix_timestamp(unix_ts).ok()
}

pub(crate) fn compute_next_page(
    headers: &HeaderMap,
    current_page: u32,
    page_limit: u32,
    returned_count: usize,
) -> Option<u32> {
    if let Some(next_from_link) = parse_rel_next_page(headers) {
        return Some(next_from_link);
    }
    if let Some(total_raw) = read_header(headers, "x-total-count")
        && let Ok(total) = total_raw.trim().parse::<u64>()
    {
        let seen = u64::from(current_page).saturating_mul(u64::from(page_limit));
        return (seen < total && returned_count > 0).then_some(current_page + 1);
    }
    None
}

fn parse_rel_next_page(headers: &HeaderMap) -> Option<u32> {
    let link_val = read_header(headers, "link")?;
    for entry in link_val.split(',') {
        let mut parts = entry.split(';').map(str::trim);
        let Some(target) = parts.next() else {
            continue;
        };
        if !parts.any(|p| p.eq_ignore_ascii_case("rel=\"next\"")) {
            continue;
        }
        let cleaned = target.trim_start_matches('<').trim_end_matches('>');
        if let Some(page) = extract_page_param(cleaned) {
            return Some(page);
        }
    }
    None
}

fn extract_page_param(url: &str) -> Option<u32> {
    let (_, query_part) = url.split_once('?')?;
    let query_only = query_part.split('#').next().unwrap_or(query_part);
    query_only.split('&').find_map(|item| {
        let (k, v) = item.split_once('=')?;
        (k == "page").then(|| v.parse::<u32>().ok()).flatten()
    })
}

pub(crate) fn read_header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers.get(key).and_then(|val| val.to_str().ok())
}

pub(crate) fn parse_url_host(url: &str) -> Option<String> {
    let stripped = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = stripped.split(['/', '?', '#']).next()?;
    let host_part = authority.rsplit('@').next().unwrap_or(authority);
    let host = host_part.split(':').next().unwrap_or(host_part);
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

pub(crate) fn build_query(pairs: &[(&str, String)]) -> String {
    let mut result = String::new();
    for (index, (name, value)) in pairs.iter().enumerate() {
        if index > 0 {
            result.push('&');
        }
        result.push_str(name);
        result.push('=');
        append_percent_encoded(&mut result, value);
    }
    result
}

fn append_percent_encoded(dest: &mut String, input: &str) {
    const UPPER_HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in input.bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if safe {
            dest.push(char::from(byte));
        } else {
            dest.push('%');
            dest.push(char::from(UPPER_HEX[(byte >> 4) as usize]));
            dest.push(char::from(UPPER_HEX[(byte & 0x0f) as usize]));
        }
    }
}
