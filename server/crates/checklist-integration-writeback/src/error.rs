//! Error types for provider-neutral external write-back (`CL-749`).

use std::fmt;

use checklist_integration_core::IntegrationRefusalCode;
use checklist_integration_edge::EdgeClientError;
use checklist_store_integrations::IntegrationStoreError;

use crate::note::ExternalNoteError;

/// Errors returned by write-back validation, planning, enqueueing, or delivery.
#[derive(Debug)]
pub enum WritebackError {
    InvalidExternalNote(ExternalNoteError),
    Store(IntegrationStoreError),
    ProviderRefusal(IntegrationRefusalCode),
    Edge(EdgeClientError),
    InvalidTransition(&'static str),
    Sqlx(sqlx::Error),
}

impl WritebackError {
    /// Stable wire error code string.
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidExternalNote(_) => "INVALID_INPUT",
            Self::Store(err) => err.code(),
            Self::ProviderRefusal(code) => code.as_str(),
            Self::Edge(_) => "INTEGRATION_EDGE_UNAVAILABLE",
            Self::InvalidTransition(_) => "INVALID_TRANSITION",
            Self::Sqlx(_) => "STORE_ERROR",
        }
    }
}

impl fmt::Display for WritebackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidExternalNote(err) => write!(f, "invalid external_note: {err}"),
            Self::Store(err) => write!(f, "integration store error: {err}"),
            Self::ProviderRefusal(code) => write!(f, "integration provider refusal: {code}"),
            Self::Edge(err) => write!(f, "integration edge error: {err}"),
            Self::InvalidTransition(msg) => write!(f, "invalid write-back transition: {msg}"),
            Self::Sqlx(err) => write!(f, "database error: {err}"),
        }
    }
}

impl std::error::Error for WritebackError {}

impl From<ExternalNoteError> for WritebackError {
    fn from(err: ExternalNoteError) -> Self {
        Self::InvalidExternalNote(err)
    }
}

impl From<IntegrationStoreError> for WritebackError {
    fn from(err: IntegrationStoreError) -> Self {
        Self::Store(err)
    }
}

impl From<IntegrationRefusalCode> for WritebackError {
    fn from(code: IntegrationRefusalCode) -> Self {
        Self::ProviderRefusal(code)
    }
}

impl From<EdgeClientError> for WritebackError {
    fn from(err: EdgeClientError) -> Self {
        Self::Edge(err)
    }
}

impl From<sqlx::Error> for WritebackError {
    fn from(err: sqlx::Error) -> Self {
        Self::Sqlx(err)
    }
}
