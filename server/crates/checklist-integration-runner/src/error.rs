//! Typed error surface for `checklist-integration-runner`.

use std::fmt;

use checklist_integration_core::IntegrationRefusalCode;
use checklist_integration_edge::EdgeClientError;
use checklist_store_integrations::IntegrationStoreError;

/// Errors returned by check scheduling, admission, execution, and diagnostics.
#[derive(Debug)]
pub enum RunnerError {
    Store(IntegrationStoreError),
    Edge(EdgeClientError),
    InvalidInput(&'static str),
    Aborted(String),
}

impl RunnerError {
    /// Stable wire error code string.
    pub fn code(&self) -> &'static str {
        match self {
            Self::Store(err) => err.code(),
            Self::Edge(_) => IntegrationRefusalCode::IntegrationEdgeUnavailable.as_str(),
            Self::InvalidInput(_) => "INVALID_INPUT",
            Self::Aborted(_) => "CHECK_RUN_ABORTED",
        }
    }
}

impl fmt::Display for RunnerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(err) => write!(f, "{err}"),
            Self::Edge(err) => write!(f, "{err}"),
            Self::InvalidInput(msg) => write!(f, "INVALID_INPUT: {msg}"),
            Self::Aborted(msg) => write!(f, "CHECK_RUN_ABORTED: {msg}"),
        }
    }
}

impl std::error::Error for RunnerError {}

impl From<IntegrationStoreError> for RunnerError {
    fn from(err: IntegrationStoreError) -> Self {
        Self::Store(err)
    }
}

impl From<EdgeClientError> for RunnerError {
    fn from(err: EdgeClientError) -> Self {
        Self::Edge(err)
    }
}
