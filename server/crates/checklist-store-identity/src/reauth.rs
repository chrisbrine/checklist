use super::challenges::{ChallengeSpec, OWNER_REAUTH, consume};
use super::pairing::{LiveIssuer, current_key, live_issuer, revoke_families};
use super::{Challenge, Credentials, CredentialsStore, now};
use checklist_domain::identity::{
    Audience, Digest, KeyPurpose, PublicKey, Signature, identifier_valid,
};
use checklist_store_core::{Error, Lane};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

const REAUTH_METHOD: &str = "POST /v1/auth/owner/reauth/finish";
const REAUTH_LIFETIME: Duration = Duration::seconds(120);
const REAUTH_ISSUE_LIMIT: i64 = 4;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReauthenticateFinish {
    pub issuer_id: String,
    pub challenge_id: Uuid,
    pub command_id: Uuid,
    pub signature: Signature,
}

impl CredentialsStore {
    pub async fn reauth_challenge(&self, issuer_id: &str) -> Result<Challenge, Error> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        // The issuer row serializes issuance across replicas and against finish.
        let (issuer, signing_key) = reauth_device(&mut tx, issuer_id).await?;
        let issued_at = now(&mut tx).await?;
        let spec = reauth_spec(
            issuer_id,
            &issuer,
            signing_key,
            installation.authority_epoch,
            issued_at,
        )?;
        let challenge = if outstanding(&mut tx, issuer_id, issued_at).await? < REAUTH_ISSUE_LIMIT {
            self.new_challenge(&mut tx, spec).await?
        } else {
            // Issuance is public. A caller who fills the quota without the key
            // cannot prevent the device from signing an existing challenge.
            let (id, nonce, expires): (Uuid, Vec<u8>, OffsetDateTime) = sqlx::query_as(
                "SELECT c.id,c.nonce,c.expires_at FROM checklist.auth_challenges c
                 JOIN checklist.identity_challenge_bindings b ON b.challenge_id=c.id
                 WHERE c.issuer_id=$1 AND c.purpose=$2 AND c.used_at IS NULL
                   AND c.expires_at>clock_timestamp() AND c.binding_digest=$3
                   AND b.incarnation=$4 AND b.authority_epoch=$5 AND b.origin=$6
                   AND b.issuer_generation=$7 AND b.method=$8
                 ORDER BY c.expires_at DESC,c.id LIMIT 1",
            )
            .bind(issuer_id)
            .bind(spec.purpose)
            .bind(spec.digest.as_bytes())
            .bind(self.primary.identity().incarnation)
            .bind(spec.epoch)
            .bind(self.origin.as_str())
            .bind(spec.generation)
            .bind(spec.method)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Conflict)?;
            self.issued_challenge(&spec, id, &nonce, expires)?
        };
        tx.commit().await?;
        Ok(challenge)
    }

    pub async fn finish_reauth(&self, request: ReauthenticateFinish) -> Result<Credentials, Error> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let id = &request.issuer_id;
        // Serialize replacement with access/refresh and with device rotation or revocation.
        let (issuer, signing_key) = reauth_device(&mut tx, id).await?;
        let spec = reauth_spec(id, &issuer, signing_key, epoch, now(&mut tx).await?)?;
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

async fn reauth_device(db: &mut PgConnection, id: &str) -> Result<(LiveIssuer, PublicKey), Error> {
    if !identifier_valid(id) {
        return Err(Error::InvalidInput);
    }
    let issuer = live_issuer(db, id, true).await?;
    if issuer.kind != Audience::Owner.issuer_kind() {
        return Err(Error::Unauthorized);
    }
    let signing_key = current_key(db, id, issuer.generation, KeyPurpose::OwnerSigning).await?;
    Ok((issuer, signing_key))
}

async fn outstanding(
    db: &mut PgConnection,
    issuer: &str,
    now: OffsetDateTime,
) -> Result<i64, Error> {
    sqlx::query(
        "DELETE FROM checklist.auth_challenges c
         WHERE c.issuer_id=$1 AND c.purpose=$2 AND c.expires_at<=$3
           AND NOT EXISTS (SELECT FROM checklist.owner_proofs p WHERE p.challenge_id=c.id)",
    )
    .bind(issuer)
    .bind(OWNER_REAUTH)
    .bind(now)
    .execute(&mut *db)
    .await?;
    let recent = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.auth_challenges
         WHERE issuer_id=$1 AND purpose=$2 AND expires_at>$3",
    )
    .bind(issuer)
    .bind(OWNER_REAUTH)
    .bind(now)
    .fetch_one(db)
    .await?;
    Ok(recent)
}

fn reauth_spec<'a>(
    id: &'a str,
    issuer: &LiveIssuer,
    signing_key: PublicKey,
    epoch: i64,
    now: OffsetDateTime,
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
        expires: now + REAUTH_LIFETIME,
    })
}
