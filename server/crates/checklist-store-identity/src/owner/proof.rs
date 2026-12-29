use super::challenge::{OwnerIntent, owner_spec};
use super::*;

impl CredentialsStore {
    pub fn admit_owner<'a>(
        &'a self, db: &'a mut PgConnection, subject: &'a CredentialIdentity,
        attempt: &'a OwnerAttempt<'a>, grant_generation: Option<i64>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), Error>> + Send + 'a>> {
        Box::pin(self.admit_owner_inner(db, subject, attempt, grant_generation))
    }
    async fn admit_owner_inner(
        &self, db: &mut PgConnection, subject: &CredentialIdentity,
        attempt: &OwnerAttempt<'_>, grant_generation: Option<i64>,
    ) -> Result<(), Error> {
        let id = attempt.id.as_uuid();
        lock_owner_intent(db, &subject.principal, attempt.id).await?;

        let reserved = sqlx::query_scalar!(
            r#"SELECT EXISTS (SELECT FROM checklist.legacy_command_ids WHERE command_id=$1) AS "reserved!""#,
            id,
        ).fetch_one(&mut *db).await?;
        if reserved {
            // 2B checks the exact legacy receipt and never executes it.
            return Ok(());
        }
        let existing = sqlx::query!(
            r#"SELECT digest::bytea AS "digest?", method, project_id::text AS "project_id?"
               FROM checklist.commands WHERE principal=$1 AND command_id=$2"#,
            &subject.principal,
            attempt.id.to_string(),
        )
        .fetch_optional(&mut *db)
        .await?;
        if let Some(existing) = existing {
            self.check_original_device(db, subject, attempt.id).await?;
            if existing.digest.as_deref() != Some(attempt.digest.as_bytes())
                || existing.method.as_deref() != Some(attempt.method)
                || existing.project_id.as_deref() != attempt.project
            {
                return Err(Error::IdempotencyConflict);
            }
            return self
                .admit_owner_replay(db, subject, attempt, grant_generation)
                .await;
        }
        self.admit_fresh_owner(db, subject, attempt, grant_generation)
            .await
    }

    async fn admit_owner_replay(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        attempt: &OwnerAttempt<'_>,
        grant_generation: Option<i64>,
    ) -> Result<(), Error> {
        // A terminal or still-queued replay cannot create a new owner proof.
        // Recoverable operations need fresh owner presence to admit more work.
        let canonical = attempt.id.to_string();
        let unavailable = |error| Error::receipt_unavailable(&canonical, error);
        let recoverable = sqlx::query_scalar!(
            r#"SELECT (state='failed' AND recoverable AND incarnation=$3) AS "recoverable!"
                   FROM checklist.operations WHERE principal=$1 AND command_id=$2 FOR UPDATE"#,
            &subject.principal,
            canonical,
            self.primary.identity().incarnation,
        )
        .fetch_optional(&mut *db)
        .await
        .map_err(Error::from)
        .map_err(unavailable)?;
        if recoverable != Some(true) {
            return Ok(());
        }
        let (envelope, _, _) = self
            .verify_owner(db, subject, attempt, grant_generation)
            .await
            .map_err(unavailable)?;
        consume(db, envelope.challenge_id)
            .await
            .map_err(unavailable)
    }

    async fn admit_fresh_owner(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        attempt: &OwnerAttempt<'_>,
        grant_generation: Option<i64>,
    ) -> Result<(), Error> {
        let headers = attempt.signature.ok_or(Error::OwnerProofRefused)?;
        let (envelope, key, stored) = self
            .verify_owner(db, subject, attempt, grant_generation)
            .await
            .map_err(fresh_proof_error)?;
        consume(db, envelope.challenge_id)
            .await
            .map_err(fresh_proof_error)?;
        let kind = if subject.is_browser_owner() {
            checklist_domain::browser_write::ProofKind::BrowserAutheliaSession
        } else {
            checklist_domain::browser_write::ProofKind::OwnerDevice
        };
        let fingerprint = key.fingerprint();
        insert_owner_proof_row(
            db,
            OwnerProofRow {
                challenge_id: envelope.challenge_id,
                device_id: &subject.id,
                device_generation: subject.generation,
                principal: &subject.principal,
                command_id: attempt.id.as_uuid(),
                action: attempt.method,
                project_id: attempt.project,
                incarnation: envelope.incarnation,
                payload_digest: attempt.digest.as_bytes(),
                key_fingerprint: fingerprint.as_bytes(),
                signature: headers.signature.as_bytes(),
                signed_envelope: stored,
                proof_kind: kind.as_str(),
            },
        )
        .await
    }

    pub async fn verify_owner_readonly(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        attempt: &OwnerAttempt<'_>,
        grant_generation: Option<i64>,
    ) -> Result<(), Error> {
        self.verify_owner(db, subject, attempt, grant_generation)
            .await
            .map(|_| ())
    }

    async fn verify_owner(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        attempt: &OwnerAttempt<'_>,
        grant_generation: Option<i64>,
    ) -> Result<
        (
            checklist_domain::identity::Envelope,
            checklist_domain::identity::PublicKey,
            Value,
        ),
        Error,
    > {
        if subject.is_browser_owner() {
            return self
                .verify_browser_owner_attempt(db, subject, attempt, grant_generation)
                .await;
        }
        let headers = attempt.signature.ok_or(Error::Unauthorized)?;
        if headers.device_id != subject.id {
            return Err(Error::Unauthorized);
        }
        let row: crate::challenges::ChallengeRow = self
            .challenge_row(db, headers.challenge_id, subject.epoch, Some(&subject.id))
            .await?;
        let spec = owner_spec(
            subject,
            OwnerIntent {
                method: attempt.method,
                project: attempt.project,
                grant_generation,
                id: attempt.id.as_uuid(),
                digest: attempt.digest,
            },
            now(db).await?,
        );
        let envelope =
            self.bound_envelope(&row, headers.challenge_id, &spec, attempt.id.as_uuid())?;
        let key = current_key(
            db,
            &subject.id,
            subject.generation,
            KeyPurpose::OwnerSigning,
        )
        .await?;
        key.verify(&envelope, &headers.signature)
            .map_err(|_| Error::Unauthorized)?;
        let stored = envelope_json(&envelope)?;
        Ok((envelope, key, stored))
    }

    pub async fn check_original_device(
        &self,
        db: &mut PgConnection,
        subject: &CredentialIdentity,
        id: CommandId,
    ) -> Result<(), Error> {
        let original = sqlx::query_scalar!(
            r#"SELECT device_id::text AS "device!" FROM checklist.owner_proofs
               WHERE principal=$1 AND command_id=$2 AND incarnation=$3
               ORDER BY admitted_at LIMIT 1"#,
            &subject.principal,
            id.as_uuid(),
            self.primary.identity().incarnation,
        )
        .fetch_optional(db)
        .await?;
        if original.as_ref().is_some_and(|id| id != &subject.id) {
            return Err(Error::Unauthorized);
        }
        Ok(())
    }
}

fn fresh_proof_error(error: Error) -> Error {
    match error {
        Error::Unauthorized => Error::OwnerProofRefused,
        error => error,
    }
}

pub(crate) struct OwnerProofRow<'a> {
    pub challenge_id: Uuid,
    pub device_id: &'a str,
    pub device_generation: i64,
    pub principal: &'a str,
    pub command_id: Uuid,
    pub action: &'a str,
    pub project_id: Option<&'a str>,
    pub incarnation: Uuid,
    pub payload_digest: &'a [u8],
    pub key_fingerprint: &'a [u8],
    pub signature: &'a [u8],
    pub signed_envelope: Value,
    pub proof_kind: &'a str,
}

pub(crate) async fn insert_owner_proof_row(
    db: &mut PgConnection,
    row: OwnerProofRow<'_>,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.owner_proofs
             (challenge_id,device_id,device_generation,principal,command_id,action,project_id,
              incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at,proof_kind)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,clock_timestamp(),$13)",
    )
    .bind(row.challenge_id)
    .bind(row.device_id)
    .bind(row.device_generation)
    .bind(row.principal)
    .bind(row.command_id)
    .bind(row.action)
    .bind(row.project_id)
    .bind(row.incarnation)
    .bind(row.payload_digest)
    .bind(row.key_fingerprint)
    .bind(row.signature)
    .bind(row.signed_envelope)
    .bind(row.proof_kind)
    .execute(db)
    .await?;
    Ok(())
}

pub(crate) async fn lock_owner_intent(
    db: &mut PgConnection,
    principal: &str,
    command_id: CommandId,
) -> Result<(), Error> {
    let key = Digest::canonical(&(principal, command_id.as_uuid()))?;
    let lock = i64::from_be_bytes(key.as_bytes()[..8].try_into().expect("fixed digest"))
        ^ 0x434c_4f57_4e45_5201;
    sqlx::query!("SELECT pg_advisory_xact_lock($1)", lock)
        .execute(&mut *db)
        .await?;
    Ok(())
}
