use super::{Error, Result, canonical};
use ring::signature::{ECDSA_P256_SHA256_FIXED, UnparsedPublicKey};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Signed<T> {
    pub statement: T,
    /// Fixed-width P-256 ECDSA signature (64 bytes).
    pub signature: Vec<u8>,
}

impl<T: Serialize> Signed<T> {
    pub fn message(purpose: &str, statement: &T) -> Result<Vec<u8>> {
        canonical(&("checklist-private-move-v1", purpose, statement))
    }

    pub(super) fn verify(&self, purpose: &str, key: &[u8]) -> Result<()> {
        UnparsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key)
            .verify(&Self::message(purpose, &self.statement)?, &self.signature)
            .map_err(|_| Error::Unproved("signature"))
    }
}

pub(super) async fn require_fresh(db: &mut PgConnection, expiry: &str) -> Result<()> {
    let expires =
        OffsetDateTime::parse(expiry, &Rfc3339).map_err(|_| Error::Invalid("invalid timestamp"))?;
    let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
        .fetch_one(db)
        .await?;
    if expires <= now || expires - now > time::Duration::minutes(30) {
        return Err(Error::Unproved("fresh bounded operator decision"));
    }
    Ok(())
}
