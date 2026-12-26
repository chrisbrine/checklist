//! HTTP status and Sentry error-detail mapping into structured `SourceError` values.

use reqwest::StatusCode;
use reqwest::header::HeaderMap;
use serde_json::Value;
use time::OffsetDateTime;

use checklist_integration_core::SourceError;

use crate::http::headers::parse_rate_limit_reset;

/// Operation context determining how HTTP 403/404/410 map to §1.7 reason codes.
#[derive(Clone, Copy)]
pub(crate) enum ErrorContext<'a> {
    Credential { required_permission: &'a str },
    Scope { scope: &'a str },
    Item { external_id: &'a str },
    General,
}

pub(crate) fn map_http_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    observed_at: OffsetDateTime,
    expires_at: Option<OffsetDateTime>,
    ctx: ErrorContext<'_>,
) -> SourceError {
    let detail = extract_sentry_detail(body);
    match status {
        StatusCode::UNAUTHORIZED => map_unauthorized(&detail, observed_at, expires_at),
        StatusCode::FORBIDDEN => map_forbidden(&detail, ctx),
        StatusCode::NOT_FOUND | StatusCode::GONE => map_not_found(&detail, status, ctx),
        StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited {
            retry_after_at: Some(parse_rate_limit_reset(headers, observed_at)),
            message: detail_or(detail, "Sentry rate limit exceeded"),
        },
        _ => SourceError::ProviderUnreachable {
            status: Some(status.as_u16()),
            message: detail_or(detail, &format!("Sentry returned HTTP {}", status.as_u16())),
        },
    }
}

pub(crate) fn map_attachment_http_error(
    status: StatusCode,
    headers: &HeaderMap,
    body: &[u8],
    observed_at: OffsetDateTime,
    filename: &str,
) -> SourceError {
    let detail = extract_sentry_detail(body);
    match status {
        StatusCode::FORBIDDEN => SourceError::AttachmentAccessDenied {
            filename: filename.to_owned(),
            message: detail_or(
                detail,
                "Sentry refused attachment access (attachment access role required)",
            ),
        },
        StatusCode::UNAUTHORIZED => SourceError::CredentialRejected {
            message: detail_or(detail, "Sentry rejected token while downloading attachment"),
        },
        StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited {
            retry_after_at: Some(parse_rate_limit_reset(headers, observed_at)),
            message: detail_or(detail, "Sentry rate limit exceeded downloading attachment"),
        },
        _ => SourceError::ProviderUnreachable {
            status: Some(status.as_u16()),
            message: detail_or(
                detail,
                &format!(
                    "Sentry attachment download returned HTTP {}",
                    status.as_u16()
                ),
            ),
        },
    }
}

fn map_unauthorized(
    detail: &str,
    observed_at: OffsetDateTime,
    expires_at: Option<OffsetDateTime>,
) -> SourceError {
    let lower = detail.to_ascii_lowercase();
    let is_expired = lower.contains("expired") || expires_at.is_some_and(|exp| exp <= observed_at);
    if is_expired {
        SourceError::CredentialExpired {
            expired_at: expires_at,
            message: detail_or(
                detail.to_owned(),
                "Sentry internal integration token expired",
            ),
        }
    } else {
        SourceError::CredentialRejected {
            message: detail_or(
                detail.to_owned(),
                "Sentry rejected the authentication token",
            ),
        }
    }
}

fn map_forbidden(detail: &str, ctx: ErrorContext<'_>) -> SourceError {
    match ctx {
        ErrorContext::Credential {
            required_permission,
        } => SourceError::PermissionMissing {
            missing_permissions: vec![required_permission.to_owned()],
            message: detail_or(
                detail.to_owned(),
                &format!("Sentry token lacks {required_permission}"),
            ),
        },
        ErrorContext::Scope { scope } => SourceError::ScopeNotFound {
            scope: scope.to_owned(),
            message: detail_or(
                detail.to_owned(),
                &format!("Sentry project '{scope}' is hidden or inaccessible"),
            ),
        },
        ErrorContext::Item { external_id } => SourceError::PermissionMissing {
            missing_permissions: vec!["Issue & Event: read & write".to_owned()],
            message: detail_or(
                detail.to_owned(),
                &format!("Sentry refused access to issue '{external_id}'"),
            ),
        },
        ErrorContext::General => SourceError::PermissionMissing {
            missing_permissions: vec!["Organization: read".to_owned()],
            message: detail_or(detail.to_owned(), "Sentry refused request (HTTP 403)"),
        },
    }
}

fn map_not_found(detail: &str, status: StatusCode, ctx: ErrorContext<'_>) -> SourceError {
    match ctx {
        ErrorContext::Scope { scope } => SourceError::ScopeNotFound {
            scope: scope.to_owned(),
            message: detail_or(
                detail.to_owned(),
                &format!("Sentry project '{scope}' was not found"),
            ),
        },
        ErrorContext::Item { external_id } => SourceError::ItemDeletedOrTransferred {
            external_id: external_id.to_owned(),
            message: detail_or(
                detail.to_owned(),
                &format!("Sentry issue '{external_id}' was deleted or transferred"),
            ),
        },
        ErrorContext::Credential { .. } | ErrorContext::General => {
            SourceError::ProviderUnreachable {
                status: Some(status.as_u16()),
                message: detail_or(detail.to_owned(), "Sentry resource not found"),
            }
        }
    }
}

fn extract_sentry_detail(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|val| {
            val.get("detail")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
        .unwrap_or_default()
}

fn detail_or(detail: String, fallback: &str) -> String {
    if detail.trim().is_empty() {
        fallback.to_owned()
    } else {
        detail
    }
}
