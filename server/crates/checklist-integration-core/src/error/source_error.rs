//! Structured errors returned by `IssueSource` adapter operations.

use std::fmt;

use time::OffsetDateTime;

use crate::error::{IntegrationReasonCode, IntegrationRefusalCode};

/// Errors returned by `IssueSource` adapter operations.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SourceError {
    CredentialRejected {
        message: String,
    },
    CredentialExpired {
        expired_at: Option<OffsetDateTime>,
        message: String,
    },
    PermissionMissing {
        missing_permissions: Vec<String>,
        message: String,
    },
    ApprovalPending {
        message: String,
    },
    InstallationMissing {
        install_url: Option<String>,
        message: String,
    },
    VaultUnavailable {
        message: String,
    },
    ScopeNotFound {
        scope: String,
        message: String,
    },
    RateLimited {
        retry_after_at: Option<OffsetDateTime>,
        message: String,
    },
    ProviderUnreachable {
        status: Option<u16>,
        message: String,
    },
    ItemDeletedOrTransferred {
        external_id: String,
        message: String,
    },
    AttachmentAccessDenied {
        filename: String,
        message: String,
    },
    AttachmentTooLarge {
        filename: String,
        max_bytes: u64,
        observed_bytes: Option<u64>,
    },
    AttachmentHostDisallowed {
        filename: String,
        host: String,
    },
    ActionUnsupported(&'static str),
    WebhookSignatureInvalid,
    InvalidInput {
        field: &'static str,
        message: String,
    },
}

impl SourceError {
    /// Structured diagnostic reason code when this error maps to §1.7 `reason_code`.
    pub const fn reason_code(&self) -> Option<IntegrationReasonCode> {
        use IntegrationReasonCode as C;
        match self {
            Self::CredentialRejected { .. } => Some(C::CredentialRejected),
            Self::CredentialExpired { .. } => Some(C::CredentialExpired),
            Self::PermissionMissing { .. } => Some(C::PermissionMissing),
            Self::ApprovalPending { .. } => Some(C::ApprovalPending),
            Self::InstallationMissing { .. } => Some(C::InstallationMissing),
            Self::VaultUnavailable { .. } => Some(C::VaultUnavailable),
            Self::ScopeNotFound { .. } => Some(C::ScopeNotFound),
            other => other.item_reason_code(),
        }
    }

    const fn item_reason_code(&self) -> Option<IntegrationReasonCode> {
        use IntegrationReasonCode as C;
        match self {
            Self::RateLimited { .. } => Some(C::RateLimited),
            Self::ProviderUnreachable { .. } => Some(C::ProviderUnreachable),
            Self::ItemDeletedOrTransferred { .. } => Some(C::ItemDeletedOrTransferred),
            Self::AttachmentAccessDenied { .. } => Some(C::AttachmentAccessDenied),
            Self::AttachmentTooLarge { .. } => Some(C::AttachmentTooLarge),
            Self::AttachmentHostDisallowed { .. } => Some(C::AttachmentHostDisallowed),
            _ => None,
        }
    }

    /// API/MCP refusal code when this error maps directly to a §1.7 refusal.
    pub const fn refusal_code(&self) -> Option<IntegrationRefusalCode> {
        match self {
            Self::CredentialRejected { .. }
            | Self::CredentialExpired { .. }
            | Self::PermissionMissing { .. }
            | Self::ApprovalPending { .. }
            | Self::InstallationMissing { .. } => {
                Some(IntegrationRefusalCode::IntegrationCredentialValidationFailed)
            }
            Self::ActionUnsupported(_) => {
                Some(IntegrationRefusalCode::IntegrationActionUnsupported)
            }
            Self::WebhookSignatureInvalid => {
                Some(IntegrationRefusalCode::IntegrationWebhookSignatureInvalid)
            }
            _ => None,
        }
    }

    /// Rate-limit retry timestamp when `SourceError::RateLimited` carries one.
    pub const fn retry_after(&self) -> Option<OffsetDateTime> {
        match self {
            Self::RateLimited { retry_after_at, .. } => *retry_after_at,
            _ => None,
        }
    }

    /// Missing permissions reported by `SourceError::PermissionMissing`.
    pub fn missing_permissions(&self) -> &[String] {
        match self {
            Self::PermissionMissing {
                missing_permissions,
                ..
            } => missing_permissions,
            _ => &[],
        }
    }
}

impl fmt::Display for SourceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CredentialRejected { message }
            | Self::CredentialExpired { message, .. }
            | Self::PermissionMissing { message, .. }
            | Self::ApprovalPending { message }
            | Self::InstallationMissing { message, .. }
            | Self::VaultUnavailable { message }
            | Self::ScopeNotFound { message, .. }
            | Self::RateLimited { message, .. }
            | Self::ProviderUnreachable { message, .. }
            | Self::ItemDeletedOrTransferred { message, .. }
            | Self::AttachmentAccessDenied { message, .. } => f.write_str(message),
            Self::AttachmentTooLarge {
                filename,
                max_bytes,
                ..
            } => write!(f, "attachment {filename} exceeds {max_bytes} byte limit"),
            Self::AttachmentHostDisallowed { filename, host } => {
                write!(f, "attachment {filename} host {host} is not allowlisted")
            }
            Self::ActionUnsupported(action) => write!(f, "unsupported action: {action}"),
            Self::WebhookSignatureInvalid => f.write_str("invalid webhook signature"),
            Self::InvalidInput { field, message } => write!(f, "invalid {field}: {message}"),
        }
    }
}

impl std::error::Error for SourceError {}
