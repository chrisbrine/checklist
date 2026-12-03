use super::challenges::{ChallengeSpec, OWNER_RECOVERY, consume, envelope_json};
use super::pairing::{inherit_owner_grants, insert_issuer, install_key, owner_state};
use super::{Challenge, Credentials, CredentialsStore, OperatorAuthority, now};
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose, EnrollmentTarget, KeyPurpose, PublicKey, Signature,
};
use checklist_store_core::{Error, Lane};
use serde_json::json;
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

const RECOVERY_METHOD: &str = "checklist admin recover-owner";

pub struct RecoveryFinish {
    pub target: EnrollmentTarget,
    pub replacement_key: PublicKey,
    pub challenge_id: Uuid,
    pub command_id: Uuid,
    pub recovery_signature: Signature,
    pub replacement_signature: Signature,
}

impl CredentialsStore {
    pub async fn recovery_challenge(
        &self,
        operator: &OperatorAuthority,
        target: &EnrollmentTarget,
    ) -> Result<Challenge, Error> {
        self.require_operator(operator)?;
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let owner = owner_state(&mut tx).await?;
        let recovery_key = PublicKey::from_sec1(&owner.recovery_public_key)?;
        if !owner.initialized {
            return Err(Error::Unauthorized);
        }
        let spec = recovery_spec(
            target,
            recovery_key,
            installation.authority_epoch,
            now(&mut tx).await?,
        )?;
        let challenge = self.new_challenge(&mut tx, spec).await?;
        tx.commit().await?;
        Ok(challenge)
    }

    pub async fn recover_owner(
        &self,
        operator: &OperatorAuthority,
        request: RecoveryFinish,
    ) -> Result<Credentials, Error> {
        self.require_operator(operator)?;
        if request.target.fingerprint != request.replacement_key.fingerprint() {
            return Err(Error::Unauthorized);
        }
        // Exclusive 2B admission fence. No old-epoch command, lease or stream
        // admission can commit after the replacement has taken authority.
        let (mut tx, installation) = self.primary.begin_exclusive_write().await?;
        let epoch = installation.authority_epoch;
        let owner = owner_state(&mut tx).await?;
        if !owner.initialized {
            return Err(Error::Unauthorized);
        }
        let recovery_key = PublicKey::from_sec1(&owner.recovery_public_key)?;
        let envelope = self
            .verify_recovery(&mut tx, &request, epoch, recovery_key)
            .await?;

        revoke_owner_authority(&mut tx, epoch).await?;
        let id = &request.target.issuer_id;
        install_recovery_owner(&mut tx, &owner, &request).await?;
        record_recovery(&mut tx, &request, epoch, &envelope).await?;
        let credentials = self
            .issue_family(
                &mut tx,
                epoch.checked_add(1).ok_or(Error::Conflict)?,
                Audience::Owner,
                id,
                1,
            )
            .await?;
        checklist_store_core::mark_semantic(&mut tx).await?;
        tx.commit().await?;
        Ok(credentials)
    }
    async fn verify_recovery(
        &self,
        db: &mut PgConnection,
        request: &RecoveryFinish,
        epoch: i64,
        recovery_key: PublicKey,
    ) -> Result<checklist_domain::identity::Envelope, Error> {
        let spec = recovery_spec(&request.target, recovery_key, epoch, now(db).await?)?;
        let challenge = self
            .challenge_row(db, request.challenge_id, epoch, None)
            .await?;
        let envelope =
            self.bound_envelope(&challenge, request.challenge_id, &spec, request.command_id)?;
        recovery_key
            .verify(&envelope, &request.recovery_signature)
            .map_err(|_| Error::Unauthorized)?;
        request
            .replacement_key
            .verify(&envelope, &request.replacement_signature)
            .map_err(|_| Error::Unauthorized)?;
        consume(db, request.challenge_id).await?;

        Ok(envelope)
    }
}

fn recovery_spec<'a>(
    target: &'a EnrollmentTarget,
    recovery_key: PublicKey,
    epoch: i64,
    now: OffsetDateTime,
) -> Result<ChallengeSpec<'a>, Error> {
    target.validate(EnrollmentPurpose::FirstOwner)?;
    if target.fingerprint == recovery_key.fingerprint() {
        return Err(Error::InvalidInput);
    }
    Ok(ChallengeSpec {
        epoch,
        issuer_id: &target.issuer_id,
        issuer_exists: false,
        generation: 1,
        purpose: OWNER_RECOVERY,
        method: RECOVERY_METHOD,
        project: None,
        grant_generation: None,
        command_id: None,
        digest: Digest::canonical(&json!({
            "target":target, "epoch":epoch.to_string(), "recovery_key":recovery_key.fingerprint(),
        }))?,
        enrollment: None,
        expires: now + Duration::seconds(120),
    })
}

async fn revoke_owner_authority(db: &mut PgConnection, epoch: i64) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.issuer_bindings SET generation=generation+1, revoked_at=clock_timestamp()
             WHERE kind='owner_device' AND revoked_at IS NULL",
    )
    .execute(&mut *db)
    .await?;
    sqlx::query!(
            "UPDATE checklist.issuer_keys k SET revoked_at=clock_timestamp() FROM checklist.issuer_bindings i
             WHERE i.id=k.issuer_id AND i.kind='owner_device' AND k.revoked_at IS NULL",
        ).execute(&mut *db).await?;
    sqlx::query!(
            "UPDATE checklist.identity_token_families f SET revoked_at=clock_timestamp()
             FROM checklist.issuer_bindings i WHERE i.id=f.issuer_id AND i.kind='owner_device' AND f.revoked_at IS NULL",
        ).execute(&mut *db).await?;
    sqlx::query!(
        "UPDATE checklist.auth_enrollments SET used_at=clock_timestamp()
             WHERE authority_epoch=$1 AND used_at IS NULL AND expires_at > clock_timestamp()",
        epoch,
    )
    .execute(&mut *db)
    .await?;
    sqlx::query!(
            "UPDATE checklist.auth_challenges c SET used_at=clock_timestamp()
             FROM checklist.identity_challenge_bindings b
             WHERE b.challenge_id=c.id AND b.authority_epoch=$1 AND c.used_at IS NULL AND c.expires_at > clock_timestamp()",
            epoch,
        ).execute(&mut *db).await?;
    sqlx::query!("UPDATE checklist.installation SET authority_epoch=authority_epoch+1")
        .execute(&mut *db)
        .await?;
    Ok(())
}

async fn record_recovery(
    db: &mut PgConnection,
    request: &RecoveryFinish,
    epoch: i64,
    envelope: &checklist_domain::identity::Envelope,
) -> Result<(), Error> {
    let id = &request.target.issuer_id;
    sqlx::query!(
            "INSERT INTO checklist.identity_owner_recoveries
             (challenge_id,previous_epoch,replacement_id,replacement_fingerprint,signature,signed_envelope,recovered_at)
             VALUES ($1,$2,$3,$4,$5,$6,clock_timestamp())",
            request.challenge_id, epoch, id, &request.target.fingerprint.as_bytes()[..],
            &request.recovery_signature.as_bytes()[..], envelope_json(envelope)?,
        ).execute(&mut *db).await?;
    Ok(())
}

async fn install_recovery_owner(
    db: &mut PgConnection,
    owner: &super::pairing::OwnerState,
    request: &RecoveryFinish,
) -> Result<(), Error> {
    let id = &request.target.issuer_id;
    insert_issuer(
        db,
        id,
        &owner.principal,
        Audience::Owner,
        Some(request.replacement_key),
    )
    .await?;
    install_key(
        db,
        owner,
        id,
        1,
        KeyPurpose::OwnerSigning,
        request.replacement_key,
    )
    .await?;
    inherit_owner_grants(db, id, &owner.principal).await?;
    Ok(())
}
