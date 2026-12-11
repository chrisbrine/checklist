//! Credential verification on the same fenced primary as the command store.

pub mod broker;
pub mod browser;
pub mod challenges;
pub mod host_report;
pub mod owner;
pub mod pairing;
mod reauth;
#[cfg(feature = "difftest-fixture")]
mod recovery;
mod tokens;

use checklist_domain::identity::Origin;
use checklist_store_core::{Error, Primary};
use ring::{hmac, rand};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;
use time::OffsetDateTime;

pub use challenges::Challenge;
pub use checklist_store_core::AuthError;
pub use pairing::{ApprovedEnrollment, PairFinish, PairStart};
pub use reauth::ReauthenticateFinish;
#[cfg(feature = "difftest-fixture")]
pub use recovery::RecoveryFinish;
pub use tokens::{CredentialIdentity, Credentials, RefreshFinish};

/// The token and code verifier key is purpose-specific and stays outside SQL.
pub struct CredentialsStore {
    primary: Arc<Primary>,
    origin: Origin,
    key: hmac::Key,
    key_version: i32,
    operator: Arc<()>,
}

/// Give this capability only to the restricted local operator channel.
pub struct OperatorAuthority(Arc<()>);

impl CredentialsStore {
    pub fn new(
        primary: Arc<Primary>,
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
                primary,
                origin,
                key: hmac::Key::new(hmac::HMAC_SHA256, verifier_key),
                key_version,
                operator,
            },
            authority,
        ))
    }

    pub fn require_operator(&self, authority: &OperatorAuthority) -> Result<(), Error> {
        if !Arc::ptr_eq(&authority.0, &self.operator) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    pub fn received_cursor_key(&self) -> hmac::Tag {
        hmac::sign(&self.key, b"checklist:received:cursor:v1")
    }

    pub fn project_cursor_key(&self) -> hmac::Tag {
        hmac::sign(&self.key, b"checklist:3A:projection-cursors:v1")
    }

    pub fn media_authoring_cursor_key(&self) -> hmac::Tag {
        hmac::sign(&self.key, b"checklist:media-authoring:v1")
    }

    fn verifier_message(&self, purpose: &str, id: uuid::Uuid, secret: &[u8; 32]) -> Vec<u8> {
        let identity = self.primary.identity();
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

pub fn json(value: &impl Serialize) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|_| Error::InvalidInput)
}

pub fn stored<T: DeserializeOwned>(value: Value) -> Result<T, Error> {
    serde_json::from_value(value).map_err(|_| Error::Conflict)
}

pub async fn now(db: &mut PgConnection) -> Result<OffsetDateTime, Error> {
    Ok(
        sqlx::query_scalar!(r#"SELECT date_trunc('second', clock_timestamp()) AS "time!""#,)
            .fetch_one(db)
            .await?,
    )
}
