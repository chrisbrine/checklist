//! Typed errors for external item intake (`CL-748`).

use std::fmt;

use checklist_integration_core::{IntegrationReasonCode, IntegrationRefusalCode, SourceError};
use checklist_integration_edge::EdgeClientError;
use checklist_store_core::Error as StoreError;
use checklist_store_integrations::IntegrationStoreError;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use time::OffsetDateTime;

/// Errors returned during external item intake, dry-run preview, or atomic commit.
#[derive(Debug)]
pub enum IntakeError {
    Store(IntegrationStoreError),
    Database(StoreError),
    Refusal {
        code: IntegrationRefusalCode,
        detail: String,
    },
    Edge {
        reason_code: Option<IntegrationReasonCode>,
        retry_after_at: Option<OffsetDateTime>,
        missing_permissions: Vec<String>,
        message: String,
    },
    EdgeUnavailable(String),
    InvalidInput(String),
}

impl IntakeError {
    /// Construct a typed refusal error.
    pub fn refusal(code: IntegrationRefusalCode, detail: impl Into<String>) -> Self {
        Self::Refusal {
            code,
            detail: detail.into(),
        }
    }

    /// Construct an invalid-input error.
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::InvalidInput(detail.into())
    }

    /// Structured diagnostic reason code when applicable (§1.7).
    pub const fn reason_code(&self) -> Option<IntegrationReasonCode> {
        match self {
            Self::Edge { reason_code, .. } => *reason_code,
            Self::EdgeUnavailable(_) => Some(IntegrationReasonCode::ProviderUnreachable),
            _ => None,
        }
    }

    /// API/MCP refusal code when applicable (§1.7).
    pub const fn refusal_code(&self) -> Option<IntegrationRefusalCode> {
        match self {
            Self::Refusal { code, .. } => Some(*code),
            Self::Store(IntegrationStoreError::Refusal { code, .. }) => Some(*code),
            Self::EdgeUnavailable(_) => Some(IntegrationRefusalCode::IntegrationEdgeUnavailable),
            _ => None,
        }
    }

    /// True when the error reflects an account-wide failure rather than a single link or item.
    pub const fn is_account_level(&self) -> bool {
        match self.reason_code() {
            Some(code) => code.is_account_level(),
            None => false,
        }
    }

    /// Convert a provider `SourceError` into an `IntakeError`.
    pub fn from_source_error(err: SourceError) -> Self {
        Self::Edge {
            reason_code: err.reason_code(),
            retry_after_at: err.retry_after(),
            missing_permissions: err.missing_permissions().to_vec(),
            message: err.to_string(),
        }
    }

    /// Convert an `EdgeClientError` into an `IntakeError`.
    pub fn from_edge_client_error(err: EdgeClientError) -> Self {
        match err {
            EdgeClientError::EdgeRefused {
                reason_code,
                missing_permissions,
                retry_after_at,
                message,
                ..
            } => Self::Edge {
                reason_code,
                retry_after_at,
                missing_permissions,
                message,
            },
            EdgeClientError::TransportUnavailable
            | EdgeClientError::ResponseTooLarge
            | EdgeClientError::InvalidResponse => Self::EdgeUnavailable(err.to_string()),
            EdgeClientError::InvalidConfig(msg) => Self::InvalidInput(msg.to_owned()),
        }
    }

    /// Map an intake error to its canonical API refusal `(code, details)` pair.
    pub fn failure_code(self) -> (&'static str, Value) {
        if let Some(code) = self.refusal_code() {
            return (code.as_str(), json!({ "detail": self.to_string() }));
        }
        match self {
            Self::InvalidInput(msg) | Self::Store(IntegrationStoreError::InvalidInput(msg)) => {
                ("INVALID_INPUT", json!({ "detail": msg }))
            }
            Self::Store(IntegrationStoreError::NotFound) => ("NOT_FOUND", json!({})),
            Self::Store(IntegrationStoreError::RevisionConflict { current_revision }) => (
                "REVISION_CONFLICT",
                json!({ "current_revision": current_revision }),
            ),
            Self::Edge {
                reason_code,
                message,
                ..
            } => (
                "INTEGRATION_PROVIDER_UNAVAILABLE",
                match reason_code {
                    Some(r) => json!({ "detail": message, "reason_code": r.as_str() }),
                    None => json!({ "detail": message }),
                },
            ),
            other => ("CONFLICT", json!({ "detail": other.to_string() })),
        }
    }

    /// Convert an intake error into a project `ReadError` for HTTP/MCP handlers.
    pub fn into_read_error(self) -> ReadError {
        if let Some(code) = self.refusal_code() {
            return ReadError::Rule(code.as_str(), json!({ "detail": self.to_string() }));
        }
        match self {
            Self::Store(IntegrationStoreError::NotFound) => StoreError::NotFound.into(),
            Self::Store(IntegrationStoreError::Store(e)) | Self::Database(e) => e.into(),
            other => {
                let (code, details) = other.failure_code();
                ReadError::Rule(code, details)
            }
        }
    }
}

impl fmt::Display for IntakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(err) => write!(f, "{err}"),
            Self::Database(err) => write!(f, "{err}"),
            Self::Refusal { code, detail } => write!(f, "{code}: {detail}"),
            Self::Edge { message, .. } => f.write_str(message),
            Self::EdgeUnavailable(msg) => write!(f, "edge unavailable: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid intake input: {msg}"),
        }
    }
}

impl std::error::Error for IntakeError {}

impl From<IntegrationStoreError> for IntakeError {
    fn from(err: IntegrationStoreError) -> Self {
        Self::Store(err)
    }
}

impl From<StoreError> for IntakeError {
    fn from(err: StoreError) -> Self {
        Self::Database(err)
    }
}

impl From<sqlx::Error> for IntakeError {
    fn from(err: sqlx::Error) -> Self {
        Self::Database(StoreError::from(err))
    }
}
