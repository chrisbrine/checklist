mod enrollment;
mod owner;
pub use owner::{BrowserOwnerChallenge, BrowserOwnerIntent, BrowserOwnerSubmission};
mod scope;

pub use enrollment::{BrowserApproval, BrowserPairFinish, BrowserPairStart};
pub use scope::{
    BrowserGrant, BrowserGrantChange, BrowserGrantRevocation, BrowserRevoke, BrowserScopeChange,
};

use checklist_domain::identity::{Digest, browser_login_valid, decode_secret};
use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::challenges::ChallengeSpec;
use crate::{Challenge, CredentialsStore};

#[derive(Clone)]
pub struct BrowserPeer<'a> {
    pub login: &'a str,
    pub origin: &'a str,
    pub session: &'a str,
}

impl BrowserPeer<'_> {
    pub(crate) fn validate(&self) -> Result<(), Error> {
        if !browser_login_valid(self.login) || decode_secret::<16>(self.session).is_err() {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }

    pub(crate) async fn check(&self, db: &mut PgConnection, issuer: &str) -> Result<(), Error> {
        self.validate()?;
        let matched: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM checklist.identity_browser_readers
             WHERE issuer_id=$1 AND login=$2 AND web_origin=$3)",
        )
        .bind(issuer)
        .bind(self.login)
        .bind(self.origin)
        .fetch_one(db)
        .await?;
        if !matched {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
}

impl crate::CredentialsStore {
    pub async fn check_browser_peer(
        &self,
        db: &mut PgConnection,
        identity: &crate::CredentialIdentity,
        peer: BrowserPeer<'_>,
    ) -> Result<(), crate::AuthError> {
        if identity.audience != checklist_domain::identity::Audience::Browser {
            return Err(Error::Unauthorized.into());
        }
        peer.check(db, &identity.id)
            .await
            .map_err(crate::AuthError::credential)
    }
}

impl CredentialsStore {
    pub(crate) async fn new_browser_challenge(
        &self,
        db: &mut PgConnection,
        spec: ChallengeSpec<'_>,
        peer: &BrowserPeer<'_>,
    ) -> Result<Challenge, Error> {
        let challenge = self.new_challenge(db, spec).await?;
        bind_session(
            db,
            challenge.envelope.challenge_id,
            Digest::canonical(&peer.session)?,
        )
        .await?;
        Ok(challenge)
    }
}

async fn bind_session(db: &mut PgConnection, challenge: Uuid, digest: Digest) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.identity_challenge_bindings SET browser_session_digest=$2
         WHERE challenge_id=$1",
    )
    .bind(challenge)
    .bind(digest.as_bytes())
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn check_challenge_session(
    db: &mut PgConnection,
    challenge: Uuid,
    peer: &BrowserPeer<'_>,
) -> Result<(), Error> {
    verify_session(db, challenge, Digest::canonical(&peer.session)?).await
}

async fn verify_session(
    db: &mut PgConnection,
    challenge: Uuid,
    digest: Digest,
) -> Result<(), Error> {
    let matched: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.identity_challenge_bindings
         WHERE challenge_id=$1 AND browser_session_digest=$2)",
    )
    .bind(challenge)
    .bind(digest.as_bytes())
    .fetch_one(db)
    .await?;
    matched.then_some(()).ok_or(Error::Unauthorized)
}
