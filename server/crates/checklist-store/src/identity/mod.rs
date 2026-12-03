//! Durable identity operations on the authoritative primary.

mod assembly;
mod broker;
mod challenges;
#[path = "../media_authoring/access.rs"]
mod media_authoring_access;
mod owner;
mod source_archives;
mod review_report;
mod pairing;
mod reauth;
mod recovery;
mod tokens;
pub(crate) mod workflow;

pub use assembly::{
    ActivityAuthority, ApprovalAttachment, CommunicationProjection, CommunicationRead, ReceiptAddress, ReceiptLocator,
};
pub use broker::{AgentEnroll, SetupChallenge, SetupFinish};
pub use challenges::Challenge;
pub use owner::{AgentAction, AgentCommand, CommandFuture, Mutation, OwnerCommand, OwnerHeaders, VerifiedOwner};
pub(crate) use owner::check_agent_project as require_worker_action;
pub use pairing::{ApprovedEnrollment, PairFinish, PairStart};
pub use reauth::ReauthenticateFinish;
pub use recovery::RecoveryFinish;
pub use tokens::{Credentials, RefreshFinish, Subject};

use crate::base::{Error, Store};
use checklist_domain::identity::{InvalidIdentity, Origin};
use ring::{hmac, rand};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use sqlx::PgConnection;
use std::{fmt, sync::Arc};
use time::OffsetDateTime;

impl From<InvalidIdentity> for Error {
    fn from(_: InvalidIdentity) -> Self {
        Self::InvalidInput
    }
}

/// The first credential check distinguishes authentication from later authority checks.
#[derive(Debug)]
pub enum AuthError {
    Unauthenticated,
    Store(Error),
}

impl AuthError {
    fn credential(error: Error) -> Self {
        match error {
            Error::Unauthorized => Self::Unauthenticated,
            other => Self::Store(other),
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Unauthenticated => Error::Unauthorized.code(),
            Self::Store(error) => error.code(),
        }
    }
}

impl fmt::Display for AuthError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for AuthError {}

impl From<Error> for AuthError {
    fn from(error: Error) -> Self {
        Self::Store(error)
    }
}

impl From<AuthError> for Error {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthenticated => Self::Unauthorized,
            AuthError::Store(error) => error,
        }
    }
}

impl From<sqlx::Error> for AuthError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.into())
    }
}

/// The token and code verifier key is purpose-specific and stays outside SQL.
pub struct IdentityService {
    pub(crate) store: Arc<Store>,
    origin: Origin,
    t3_origin: Option<Origin>,
    source_maintenance: Option<Arc<checklist_objects::backend::Maintenance>>,
    key: hmac::Key,
    key_version: i32,
    operator: Arc<()>,
}

/// Give this capability only to the restricted local operator channel.
pub struct OperatorAuthority(Arc<()>);

impl IdentityService {
    pub fn new(
        store: impl Into<Arc<Store>>,
        origin: Origin,
        verifier_key: &[u8; 32],
        key_version: i32,
    ) -> Result<(Self, OperatorAuthority), Error> {
        if key_version < 1 {
            return Err(Error::InvalidInput);
        }
        let operator = Arc::new(());
        let authority = OperatorAuthority(operator.clone());
        Ok((
            Self {
                store: store.into(),
                origin,
                t3_origin: None,
                source_maintenance: None,
                key: hmac::Key::new(hmac::HMAC_SHA256, verifier_key),
                key_version,
                operator,
            },
            authority,
        ))
    }
    pub fn with_t3_origin(mut self, origin: Option<Origin>) -> Self {
        self.t3_origin = origin;
        self
    }
    pub fn t3_origin(&self) -> Option<&Origin> {
        self.t3_origin.as_ref()
    }
    pub fn with_source_maintenance(
        mut self, backend: Option<Arc<checklist_objects::backend::Maintenance>>,
    ) -> Self {
        self.source_maintenance = backend;
        self
    }

    /// Called by the control plane as soon as primary continuity becomes unproved.
    pub fn block_primary(&self) {
        self.store.block_primary();
    }

    pub(crate) fn require_operator(&self, authority: &OperatorAuthority) -> Result<(), Error> {
        if !Arc::ptr_eq(&authority.0, &self.operator) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    fn verifier_message(&self, purpose: &str, id: uuid::Uuid, secret: &[u8; 32]) -> Vec<u8> {
        let identity = self.store.identity();
        let mut message = b"checklist:identity:verifier:v1\0".to_vec();
        message.extend_from_slice(identity.server_id.as_bytes());
        message.extend_from_slice(identity.incarnation.as_bytes());
        message.extend_from_slice(id.as_bytes());
        message.extend_from_slice(purpose.as_bytes());
        message.push(0);
        message.extend_from_slice(secret);
        message
    }

    fn seal(&self, purpose: &str, id: uuid::Uuid, secret: &[u8; 32]) -> Vec<u8> {
        hmac::sign(&self.key, &self.verifier_message(purpose, id, secret))
            .as_ref()
            .to_vec()
    }

    fn check_verifier(
        &self,
        purpose: &str,
        id: uuid::Uuid,
        secret: &[u8; 32],
        version: i32,
        verifier: &[u8],
    ) -> Result<(), Error> {
        if version != self.key_version {
            return Err(Error::Unauthorized);
        }
        hmac::verify(
            &self.key,
            &self.verifier_message(purpose, id, secret),
            verifier,
        )
        .map_err(|_| Error::Unauthorized)
    }
}

fn secret() -> Result<[u8; 32], Error> {
    use rand::SecureRandom;
    let mut bytes = [0; 32];
    rand::SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| Error::Conflict)?;
    Ok(bytes)
}

fn json(value: &impl Serialize) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|_| Error::InvalidInput)
}

fn stored<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|_| Error::Conflict)
}

async fn now(db: &mut PgConnection) -> Result<OffsetDateTime, Error> {
    Ok(
        sqlx::query_scalar!(r#"SELECT date_trunc('second', clock_timestamp()) AS "time!""#,)
            .fetch_one(db)
            .await?,
    )
}
