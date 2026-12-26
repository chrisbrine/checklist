//! Classification of edge errors into transient retry, account health, link health, or item-gone (§2.1, §6.1).

use checklist_integration_core::IntegrationReasonCode;
use checklist_integration_edge::EdgeClientError;
use time::OffsetDateTime;

pub(super) enum ErrorDisposition {
    Transient {
        reason_code: IntegrationReasonCode,
        retry_after_secs: Option<i64>,
    },
    AccountPermanent {
        reason_code: IntegrationReasonCode,
        missing_permissions: Vec<String>,
        message: String,
    },
    LinkPermanent {
        reason_code: IntegrationReasonCode,
        message: String,
    },
    ItemGone {
        message: String,
    },
    Permanent {
        reason_code: Option<IntegrationReasonCode>,
        message: String,
    },
}

pub(super) fn classify_edge_error(err: &EdgeClientError, now: OffsetDateTime) -> ErrorDisposition {
    match err {
        EdgeClientError::TransportUnavailable
        | EdgeClientError::ResponseTooLarge
        | EdgeClientError::InvalidResponse => ErrorDisposition::Transient {
            reason_code: IntegrationReasonCode::ProviderUnreachable,
            retry_after_secs: None,
        },
        EdgeClientError::InvalidConfig(msg) => ErrorDisposition::Permanent {
            reason_code: None,
            message: (*msg).to_owned(),
        },
        EdgeClientError::EdgeRefused {
            status,
            reason_code,
            missing_permissions,
            retry_after_at,
            message,
            ..
        } => classify_refused(
            RefusedMeta {
                status: *status,
                reason_code: *reason_code,
                missing_permissions,
                retry_after_at: *retry_after_at,
                message,
            },
            now,
        ),
    }
}

struct RefusedMeta<'a> {
    status: u16,
    reason_code: Option<IntegrationReasonCode>,
    missing_permissions: &'a [String],
    retry_after_at: Option<OffsetDateTime>,
    message: &'a str,
}

fn classify_refused(meta: RefusedMeta<'_>, now: OffsetDateTime) -> ErrorDisposition {
    let retry_secs = meta
        .retry_after_at
        .map(|ts| (ts - now).whole_seconds().clamp(1, 86_400));
    match meta.reason_code {
        Some(code) if code.is_account_level() => ErrorDisposition::AccountPermanent {
            reason_code: code,
            missing_permissions: meta.missing_permissions.to_vec(),
            message: meta.message.to_owned(),
        },
        Some(IntegrationReasonCode::ScopeNotFound) => ErrorDisposition::LinkPermanent {
            reason_code: IntegrationReasonCode::ScopeNotFound,
            message: meta.message.to_owned(),
        },
        Some(IntegrationReasonCode::ItemDeletedOrTransferred) => ErrorDisposition::ItemGone {
            message: meta.message.to_owned(),
        },
        Some(
            code
            @ (IntegrationReasonCode::RateLimited | IntegrationReasonCode::ProviderUnreachable),
        ) => ErrorDisposition::Transient {
            reason_code: code,
            retry_after_secs: retry_secs,
        },
        _ if meta.status == 429 => ErrorDisposition::Transient {
            reason_code: IntegrationReasonCode::RateLimited,
            retry_after_secs: retry_secs,
        },
        _ if meta.status >= 500 => ErrorDisposition::Transient {
            reason_code: IntegrationReasonCode::ProviderUnreachable,
            retry_after_secs: retry_secs,
        },
        other => ErrorDisposition::Permanent {
            reason_code: other,
            message: meta.message.to_owned(),
        },
    }
}
