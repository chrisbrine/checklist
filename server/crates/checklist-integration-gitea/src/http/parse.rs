//! HTTP status/error mapping, rate-limit backoff parsing, pagination and URL helpers.

use checklist_integration_core::{ProviderHttp, SourceError};
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use time::OffsetDateTime;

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
        StatusCode::UNAUTHORIZED => ProviderHttp::classify_unauthorized(detail, now, None),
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
    ProviderHttp::parse_retry_after(
        read_header(headers, "retry-after"),
        read_header(headers, "x-ratelimit-reset"),
        now,
    )
}

pub(crate) fn compute_next_page(
    headers: &HeaderMap,
    current_page: u32,
    page_limit: u32,
    returned_count: usize,
) -> Option<u32> {
    ProviderHttp::compute_next_page(
        read_header(headers, "link"),
        read_header(headers, "x-total-count"),
        current_page,
        page_limit,
        returned_count,
    )
}

pub(crate) fn read_header<'a>(headers: &'a HeaderMap, key: &str) -> Option<&'a str> {
    headers.get(key).and_then(|val| val.to_str().ok())
}

pub(crate) fn build_query(pairs: &[(&str, String)]) -> String {
    ProviderHttp::encode_query_string(pairs)
}
