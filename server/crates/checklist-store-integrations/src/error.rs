//! Errors returned by external integration store operations.

use std::fmt;

use checklist_integration_core::IntegrationRefusalCode;
use checklist_store_core::Error as StoreError;
use checklist_store_projects::Fault;

/// Typed error surface for `checklist-store-integrations`.
#[derive(Debug)]
pub enum IntegrationStoreError {
    Store(StoreError),
    Refusal {
        code: IntegrationRefusalCode,
        detail: String,
    },
    RevisionConflict {
        current_revision: i64,
    },
    NotFound,
    InvalidInput(String),
    Conflict(String),
}

impl IntegrationStoreError {
    pub fn refusal(code: IntegrationRefusalCode, detail: impl Into<String>) -> Self {
        Self::Refusal {
            code,
            detail: detail.into(),
        }
    }

    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::InvalidInput(detail.into())
    }

    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::Conflict(detail.into())
    }

    /// Stable wire error code string.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Store(err) => err.code(),
            Self::Refusal { code, .. } => code.as_str(),
            Self::RevisionConflict { .. } => "REVISION_CONFLICT",
            Self::NotFound => "NOT_FOUND",
            Self::InvalidInput(_) => "INVALID_INPUT",
            Self::Conflict(_) => "CONFLICT",
        }
    }

    /// Map into the core `StoreError` surface for runtime startup/recovery hooks.
    pub fn into_store_error(self) -> StoreError {
        match self {
            Self::Store(err) => err,
            Self::NotFound => StoreError::NotFound,
            Self::InvalidInput(_) => StoreError::InvalidInput,
            Self::Refusal { .. } | Self::RevisionConflict { .. } | Self::Conflict(_) => {
                StoreError::Conflict
            }
        }
    }
}

impl fmt::Display for IntegrationStoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(err) => write!(f, "{err}"),
            Self::Refusal { code, detail } => write!(f, "{code}: {detail}"),
            Self::RevisionConflict { current_revision } => {
                write!(f, "REVISION_CONFLICT (current={current_revision})")
            }
            Self::NotFound => f.write_str("NOT_FOUND"),
            Self::InvalidInput(msg) => write!(f, "INVALID_INPUT: {msg}"),
            Self::Conflict(msg) => write!(f, "CONFLICT: {msg}"),
        }
    }
}

impl std::error::Error for IntegrationStoreError {}

impl From<StoreError> for IntegrationStoreError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::NotFound => Self::NotFound,
            StoreError::InvalidInput => Self::InvalidInput("invalid store input".into()),
            other => Self::Store(other),
        }
    }
}

impl From<sqlx::Error> for IntegrationStoreError {
    fn from(err: sqlx::Error) -> Self {
        Self::Store(StoreError::from(err))
    }
}

impl From<Fault> for IntegrationStoreError {
    fn from(fault: Fault) -> Self {
        match fault {
            Fault::Store(err) => Self::from(err),
            Fault::Rule("NOT_FOUND", _) => Self::NotFound,
            Fault::Rule("REVISION_CONFLICT", details) => Self::RevisionConflict {
                current_revision: details["current_revision"].as_i64().unwrap_or(0),
            },
            Fault::Rule(code, details) => Self::Conflict(format!("{code}: {details}")),
        }
    }
}

/// Extract PostgreSQL constraint name from a `sqlx::Error` unique violation (`23505`).
pub(crate) fn unique_violation_constraint(err: &sqlx::Error) -> Option<&str> {
    let db_err = err.as_database_error()?;
    (db_err.code().as_deref() == Some("23505"))
        .then(|| db_err.constraint())
        .flatten()
}
