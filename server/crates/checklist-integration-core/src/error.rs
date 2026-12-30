//! Integration refusal codes, structured diagnostic reason codes and source errors.

mod source_error;

use std::fmt;

use serde::{Deserialize, Serialize};

pub use source_error::SourceError;

/// API and MCP refusal codes defined in `docs/external-integrations.md` §1.7.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
#[repr(usize)]
pub enum IntegrationRefusalCode {
    IntegrationProviderUnknown = 0,
    IntegrationProviderDisabled = 1,
    IntegrationCredentialInMcpArg = 2,
    IntegrationCredentialHandleInvalid = 3,
    IntegrationCredentialValidationFailed = 4,
    IntegrationScopeAlreadyLinked = 5,
    IntegrationItemAlreadyLinked = 6,
    IntegrationLinkPausedRestore = 7,
    IntegrationCheckIntervalInvalid = 8,
    IntegrationActionUnsupported = 9,
    IntegrationEdgeUnavailable = 10,
    IntegrationWebhookSignatureInvalid = 11,
    IntegrationOwnerOrOrchestratorRequired = 12,
    HumanChannelRequired = 13,
}

const REFUSAL_META: [(&str, u16); 14] = [
    ("INTEGRATION_PROVIDER_UNKNOWN", 400),
    ("INTEGRATION_PROVIDER_DISABLED", 409),
    ("INTEGRATION_CREDENTIAL_IN_MCP_ARG", 400),
    ("INTEGRATION_CREDENTIAL_HANDLE_INVALID", 400),
    ("INTEGRATION_CREDENTIAL_VALIDATION_FAILED", 422),
    ("INTEGRATION_SCOPE_ALREADY_LINKED", 409),
    ("INTEGRATION_ITEM_ALREADY_LINKED", 409),
    ("INTEGRATION_LINK_PAUSED_RESTORE", 409),
    ("INTEGRATION_CHECK_INTERVAL_INVALID", 400),
    ("INTEGRATION_ACTION_UNSUPPORTED", 400),
    ("INTEGRATION_EDGE_UNAVAILABLE", 503),
    ("INTEGRATION_WEBHOOK_SIGNATURE_INVALID", 401),
    ("INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED", 403),
    ("HUMAN_CHANNEL_REQUIRED", 403),
];

impl IntegrationRefusalCode {
    /// Wire refusal code string.
    pub const fn as_str(self) -> &'static str {
        REFUSAL_META[self as usize].0
    }

    /// HTTP status code paired with this refusal in §1.7.
    pub const fn http_status(self) -> u16 {
        REFUSAL_META[self as usize].1
    }
}

impl fmt::Display for IntegrationRefusalCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Ownership scope of a diagnostic reason code (§1.7, §2.1).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasonScope {
    Account,
    Link,
    LinkOrRun,
    Item,
    Attachment,
}

/// Shared diagnostic and UI `reason_code` vocabulary (§1.7).
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(usize)]
pub enum IntegrationReasonCode {
    CredentialRejected = 0,
    CredentialExpired = 1,
    PermissionMissing = 2,
    ApprovalPending = 3,
    InstallationMissing = 4,
    VaultUnavailable = 5,
    ScopeNotFound = 6,
    RateLimited = 7,
    ProviderUnreachable = 8,
    ItemDeletedOrTransferred = 9,
    AttachmentAccessDenied = 10,
    AttachmentTooLarge = 11,
    AttachmentHostDisallowed = 12,
    PausedAfterRestore = 13,
}

const REASON_META: [(&str, ReasonScope); 14] = [
    ("credential_rejected", ReasonScope::Account),
    ("credential_expired", ReasonScope::Account),
    ("permission_missing", ReasonScope::Account),
    ("approval_pending", ReasonScope::Account),
    ("installation_missing", ReasonScope::Account),
    ("vault_unavailable", ReasonScope::Account),
    ("scope_not_found", ReasonScope::Link),
    ("rate_limited", ReasonScope::LinkOrRun),
    ("provider_unreachable", ReasonScope::LinkOrRun),
    ("item_deleted_or_transferred", ReasonScope::Item),
    ("attachment_access_denied", ReasonScope::Attachment),
    ("attachment_too_large", ReasonScope::Attachment),
    ("attachment_host_disallowed", ReasonScope::Attachment),
    ("paused_after_restore", ReasonScope::Link),
];

impl IntegrationReasonCode {
    /// Wire `reason_code` string.
    pub const fn as_str(self) -> &'static str {
        REASON_META[self as usize].0
    }

    /// Scope affected by this reason code.
    pub const fn scope(self) -> ReasonScope {
        REASON_META[self as usize].1
    }

    /// True only for account-wide failures that transition `integration_connections` to `needs_attention`.
    pub const fn is_account_level(self) -> bool {
        matches!(self.scope(), ReasonScope::Account)
    }
}

impl fmt::Display for IntegrationReasonCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Errors produced when validating a provider manifest or building a registry.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RegistryValidationError {
    UnsupportedRegistryVersion {
        provider_id: String,
        found: u32,
        expected: u32,
    },
    DuplicateProviderId(String),
    InvalidField {
        provider_id: String,
        field: &'static str,
        reason: String,
    },
}

impl RegistryValidationError {
    pub(crate) fn invalid(
        provider_id: impl Into<String>,
        field: &'static str,
        reason: impl Into<String>,
    ) -> Self {
        Self::InvalidField {
            provider_id: provider_id.into(),
            field,
            reason: reason.into(),
        }
    }
}

impl fmt::Display for RegistryValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedRegistryVersion {
                provider_id,
                found,
                expected,
            } => {
                write!(
                    f,
                    "provider {provider_id} registry_version {found} != expected {expected}"
                )
            }
            Self::DuplicateProviderId(id) => write!(f, "duplicate provider id: {id}"),
            Self::InvalidField {
                provider_id,
                field,
                reason,
            } => {
                write!(f, "provider {provider_id} invalid {field}: {reason}")
            }
        }
    }
}

impl std::error::Error for RegistryValidationError {}
