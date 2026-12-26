//! Error types for external activity detection, snapshot refresh and note delivery.

use std::fmt;

use checklist_store_core::Error as StoreError;
use checklist_store_integrations::IntegrationStoreError;
use checklist_store_projects::Fault;

/// Errors returned while processing external activity changes on linked tickets.
#[derive(Debug)]
pub enum ActivityError {
    Store(StoreError),
    IntegrationStore(IntegrationStoreError),
    Rule(&'static str),
    Snapshot(String),
    InvalidInput(String),
    Serialization(String),
}

impl fmt::Display for ActivityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Store(err) => write!(f, "store error: {err}"),
            Self::IntegrationStore(err) => write!(f, "integration store error: {err}"),
            Self::Rule(code) => write!(f, "checklist rule refusal: {code}"),
            Self::Snapshot(msg) => write!(f, "snapshot storage error: {msg}"),
            Self::InvalidInput(msg) => write!(f, "invalid activity input: {msg}"),
            Self::Serialization(msg) => write!(f, "serialization error: {msg}"),
        }
    }
}

impl std::error::Error for ActivityError {}

impl From<StoreError> for ActivityError {
    fn from(err: StoreError) -> Self {
        Self::Store(err)
    }
}

impl From<sqlx::Error> for ActivityError {
    fn from(err: sqlx::Error) -> Self {
        Self::Store(err.into())
    }
}

impl From<IntegrationStoreError> for ActivityError {
    fn from(err: IntegrationStoreError) -> Self {
        Self::IntegrationStore(err)
    }
}

impl From<Fault> for ActivityError {
    fn from(err: Fault) -> Self {
        match err {
            Fault::Store(store) => Self::Store(store),
            Fault::Rule(code, _) => Self::Rule(code),
        }
    }
}
