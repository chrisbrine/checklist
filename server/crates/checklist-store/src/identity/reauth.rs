use super::challenges::{ChallengeSpec, OWNER_REAUTH, consume};
use super::pairing::{LiveIssuer, current_key, live_issuer, revoke_families};
use super::{Challenge, Credentials, IdentityService, now};
use crate::base::{Error, Lane};
use checklist_domain::identity::{
    Audience, Digest, KeyPurpose, PublicKey, Signature, identifier_valid,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgConnection;
use time::Duration;
use uuid::Uuid;

const REAUTH_METHOD: &str = "POST /v1/auth/owner/reauth/finish";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReauthenticateFinish {
    pub issuer_id: String,
    pub challenge_id: Uuid,
    pub command_id: Uuid,
    pub signature: Signature,
}

impl IdentityService {
    pub async fn reauth_challenge(&self, issuer_id: &str) -> Result<Challenge, Error> {
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let (issuer, signing_key) = reauth_device(&mut tx, issuer_id, false).await?;
        let spec = reauth_spec(
            &mut tx,
            issuer_id,
            &issuer,
            signing_key,
            installation.authority_epoch,
        )
        .await?;
        let challenge = self.new_challenge(&mut tx, spec).await?;
        tx.commit().await?;
        Ok(challenge)
    }

    pub async fn finish_reauth(&self, request: ReauthenticateFinish) -> Result<Credentials, Error> {
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let id = &request.issuer_id;
        // Serialize replacement with access/refresh and with device rotation or revocation.
        let (issuer, signing_key) = reauth_device(&mut tx, id, true).await?;
        let spec = reauth_spec(&mut tx, id, &issuer, signing_key, epoch).await?;
        let row = self
            .challenge_row(&mut tx, request.challenge_id, epoch, Some(id))
            .await?;
        let envelope =
            self.bound_envelope(&row, request.challenge_id, &spec, request.command_id)?;
        signing_key
            .verify(&envelope, &request.signature)
            .map_err(|_| Error::Unauthorized)?;
        consume(&mut tx, request.challenge_id).await?;
        revoke_families(&mut tx, id).await?;
        let credentials = self
            .issue_family(&mut tx, epoch, Audience::Owner, id, issuer.generation)
            .await?;
        tx.commit().await?;
        Ok(credentials)
    }
}

async fn reauth_device(
    db: &mut PgConnection,
    id: &str,
    exclusive: bool,
) -> Result<(LiveIssuer, PublicKey), Error> {
    if !identifier_valid(id) {
        return Err(Error::InvalidInput);
    }
    let issuer = live_issuer(db, id, exclusive).await?;
    if issuer.kind != Audience::Owner.issuer_kind() {
        return Err(Error::Unauthorized);
    }
    let signing_key = current_key(db, id, issuer.generation, KeyPurpose::OwnerSigning).await?;
    Ok((issuer, signing_key))
}

async fn reauth_spec<'a>(
    db: &mut PgConnection,
    id: &'a str,
    issuer: &LiveIssuer,
    signing_key: PublicKey,
    epoch: i64,
) -> Result<ChallengeSpec<'a>, Error> {
    Ok(ChallengeSpec {
        epoch,
        issuer_id: id,
        issuer_exists: true,
        generation: issuer.generation,
        purpose: OWNER_REAUTH,
        method: REAUTH_METHOD,
        project: None,
        grant_generation: None,
        command_id: None,
        digest: Digest::canonical(&json!({
            "epoch": epoch.to_string(), "signing_key": signing_key.fingerprint(),
        }))?,
        enrollment: None,
        expires: now(db).await? + Duration::seconds(120),
    })
}
