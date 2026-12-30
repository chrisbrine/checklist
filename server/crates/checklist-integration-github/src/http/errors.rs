//! GitHub HTTP status mapping, header parsing (`Link`, `Retry-After`, expiry) and query encoding.

use checklist_integration_core::{ProviderHttp, SourceError};
use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use time::{OffsetDateTime, PrimitiveDateTime};

use crate::http::NotFoundKind;
use crate::wire::GhErrorPayload;

pub(super) fn map_http_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    now: OffsetDateTime,
    not_found: &NotFoundKind,
) -> SourceError {
    let message = extract_error_message(body, status);
    match status {
        StatusCode::UNAUTHORIZED => ProviderHttp::classify_unauthorized(message, now, None),
        StatusCode::FORBIDDEN => map_forbidden(headers, message, now, not_found),
        StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited {
            retry_after_at: parse_retry_after(headers, now),
            message,
        },
        StatusCode::NOT_FOUND | StatusCode::GONE | StatusCode::MOVED_PERMANENTLY => {
            map_not_found(not_found, message)
        }
        _ => SourceError::ProviderUnreachable {
            status: Some(status.as_u16()),
            message,
        },
    }
}

fn map_forbidden(
    headers: &HeaderMap,
    message: String,
    now: OffsetDateTime,
    not_found: &NotFoundKind,
) -> SourceError {
    let lower = message.to_ascii_lowercase();
    let rate_zero = header_str(headers, "x-ratelimit-remaining") == Some("0");
    if rate_zero || headers.contains_key("retry-after") || lower.contains("rate limit") {
        return SourceError::RateLimited {
            retry_after_at: parse_retry_after(headers, now),
            message,
        };
    }
    if lower.contains("approval") || lower.contains("pending") {
        return SourceError::ApprovalPending { message };
    }
    let missing = parse_missing_permissions(headers, &lower);
    if !missing.is_empty() || lower.contains("permission") || lower.contains("not accessible") {
        let missing_permissions = if missing.is_empty() {
            vec!["issues:write".to_owned(), "metadata:read".to_owned()]
        } else {
            missing
        };
        return SourceError::PermissionMissing {
            missing_permissions,
            message,
        };
    }
    match not_found {
        NotFoundKind::Scope(scope) => SourceError::ScopeNotFound {
            scope: scope.clone(),
            message,
        },
        _ => SourceError::PermissionMissing {
            missing_permissions: vec!["issues:write".to_owned()],
            message,
        },
    }
}

fn map_not_found(not_found: &NotFoundKind, message: String) -> SourceError {
    match not_found {
        NotFoundKind::Item(external_id) => SourceError::ItemDeletedOrTransferred {
            external_id: external_id.clone(),
            message,
        },
        NotFoundKind::Scope(scope) => SourceError::ScopeNotFound {
            scope: scope.clone(),
            message,
        },
        NotFoundKind::Installation => SourceError::InstallationMissing {
            install_url: None,
            message,
        },
        NotFoundKind::OptionalResource => SourceError::ProviderUnreachable {
            status: Some(404),
            message,
        },
    }
}

fn extract_error_message(body: &[u8], status: StatusCode) -> String {
    serde_json::from_slice::<GhErrorPayload>(body)
        .ok()
        .and_then(|p| p.message)
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| format!("GitHub API returned HTTP {}", status.as_u16()))
}

fn parse_missing_permissions(headers: &HeaderMap, lower_message: &str) -> Vec<String> {
    let mut missing = Vec::new();
    if let Some(accepted) = header_str(headers, "x-accepted-github-permissions") {
        parse_accepted_permissions_header(accepted, &mut missing);
    }
    if missing.is_empty() {
        if lower_message.contains("issues") {
            missing.push("issues:write".to_owned());
        }
        if lower_message.contains("metadata") {
            missing.push("metadata:read".to_owned());
        }
    }
    missing
}

fn parse_accepted_permissions_header(accepted: &str, out: &mut Vec<String>) {
    for part in accepted.split(',') {
        let Some((name, level)) = part.trim().split_once('=') else {
            continue;
        };
        let normalized = format!(
            "{}:{}",
            name.trim().to_ascii_lowercase(),
            level.trim().to_ascii_lowercase()
        );
        if !out.contains(&normalized) {
            out.push(normalized);
        }
    }
}

fn parse_retry_after(headers: &HeaderMap, now: OffsetDateTime) -> Option<OffsetDateTime> {
    ProviderHttp::parse_retry_after(
        header_str(headers, "retry-after"),
        header_str(headers, "x-ratelimit-reset"),
        now,
    )
}

pub(crate) fn parse_github_expiration_header(headers: &HeaderMap) -> Option<OffsetDateTime> {
    let raw = header_str(headers, "github-authentication-token-expiration")?.trim();
    if let Ok(ts) = OffsetDateTime::parse(raw, &time::format_description::well_known::Rfc3339) {
        return Some(ts);
    }
    let stripped = raw.strip_suffix(" UTC").unwrap_or(raw);
    let format = time::format_description::parse_borrowed::<2>(
        "[year]-[month]-[day] [hour]:[minute]:[second]",
    )
    .ok()?;
    PrimitiveDateTime::parse(stripped, &format)
        .ok()
        .map(PrimitiveDateTime::assume_utc)
}

pub(crate) fn parse_link_next_page(headers: &HeaderMap) -> Option<u32> {
    header_str(headers, "link").and_then(ProviderHttp::parse_link_next_page)
}

pub(crate) fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

pub(crate) fn extract_https_host(url: &str) -> Option<String> {
    ProviderHttp::extract_http_host(url)
}

pub(crate) fn encode_query_string(params: &[(&str, String)]) -> String {
    ProviderHttp::encode_query_string(params)
}
