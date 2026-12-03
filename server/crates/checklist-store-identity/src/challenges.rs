use super::{CredentialsStore, json, secret};
use checklist_domain::identity::{Digest, Envelope, encode_secret};
use checklist_store_core::Error;
use serde::Serialize;
use serde_json::Value;
use sqlx::PgConnection;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Serialize)]
pub struct Challenge {
    #[serde(flatten)]
    pub envelope: Envelope,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approval_id: Option<Uuid>,
}

mod purpose {
    pub const OWNER_PAIR: &str = "owner_pair";
    pub const MACHINE_PAIR: &str = "machine_pair";
    pub const OWNER_COMMAND: &str = "owner_command";
    pub const OWNER_REAUTH: &str = "owner_reauth";
    pub const AGENT_ENROLL: &str = "agent_enroll";
    pub const TOKEN_REFRESH: &str = "token_refresh";
    #[cfg(feature = "difftest-fixture")]
    pub const OWNER_RECOVERY: &str = "owner_recovery";
}
pub use purpose::*;

pub struct ChallengeSpec<'a> {
    pub epoch: i64,
    pub issuer_id: &'a str,
    pub issuer_exists: bool,
    pub generation: i64,
    pub purpose: &'static str,
    pub method: &'a str,
    pub project: Option<&'a str>,
    pub grant_generation: Option<i64>,
    pub command_id: Option<Uuid>,
    pub digest: Digest,
    pub enrollment: Option<(Uuid, &'static str)>,
    pub expires: OffsetDateTime,
}

pub struct ChallengeRow {
    purpose: String,
    nonce: Vec<u8>,
    expires_at: OffsetDateTime,
    binding_digest: Vec<u8>,
    enrollment_id: Option<Uuid>,
    incarnation: Uuid,
    authority_epoch: i64,
    origin: String,
    issuer_generation: i64,
    method: String,
    project_id: Option<String>,
    grant_generation: Option<i64>,
    command_id: Option<Uuid>,
}

impl CredentialsStore {
    pub async fn new_challenge(
        &self,
        db: &mut PgConnection,
        spec: ChallengeSpec<'_>,
    ) -> Result<Challenge, Error> {
        let id = Uuid::new_v4();
        let nonce = secret()?;
        let identity = self.primary.identity();
        insert_challenge(db, id, &spec, &nonce).await?;
        self.insert_challenge_binding(db, id, &spec, identity.incarnation)
            .await?;
        self.issued_challenge(&spec, id, &nonce, spec.expires)
    }

    async fn insert_challenge_binding(
        &self,
        db: &mut PgConnection,
        id: Uuid,
        spec: &ChallengeSpec<'_>,
        incarnation: Uuid,
    ) -> Result<(), Error> {
        sqlx::query!(
            "INSERT INTO checklist.identity_challenge_bindings
             (challenge_id,incarnation,authority_epoch,origin,issuer_generation,
              method,project_id,command_id,grant_generation)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)",
            id,
            incarnation,
            spec.epoch,
            self.origin.as_str(),
            spec.generation,
            spec.method,
            spec.project,
            spec.command_id,
            spec.grant_generation,
        )
        .execute(db)
        .await?;
        Ok(())
    }

    pub(super) fn issued_challenge(
        &self,
        spec: &ChallengeSpec<'_>,
        id: Uuid,
        nonce: &[u8],
        expires: OffsetDateTime,
    ) -> Result<Challenge, Error> {
        let identity = self.primary.identity();
        Ok(Challenge {
            envelope: Envelope {
                v: 1,
                purpose: spec.purpose.to_owned(),
                server_id: identity.server_id,
                incarnation: identity.incarnation,
                origin: self.origin.as_str().to_owned(),
                issuer_id: spec.issuer_id.to_owned(),
                issuer_generation: spec.generation.to_string(),
                challenge_id: id,
                challenge_nonce: encode_secret(nonce),
                expires_at: expires.format(&Rfc3339).map_err(|_| Error::Conflict)?,
                method: spec.method.to_owned(),
                project_id: spec.project.map(str::to_owned),
                command_id: spec.command_id.unwrap_or(Uuid::nil()),
                payload_sha256: spec.digest,
            },
            approval_id: spec.enrollment.map(|(id, _)| id),
        })
    }

    pub async fn challenge_row(
        &self,
        db: &mut PgConnection,
        id: Uuid,
        epoch: i64,
        issuer: Option<&str>,
    ) -> Result<ChallengeRow, Error> {
        sqlx::query_as!(
            ChallengeRow,
            r#"SELECT c.purpose, c.nonce, c.expires_at, c.binding_digest::bytea AS "binding_digest!",
                      c.enrollment_id, b.incarnation, b.authority_epoch::bigint AS "authority_epoch!",
                      b.origin, b.issuer_generation::bigint AS "issuer_generation!", b.method,
                      b.project_id::text AS "project_id?", b.command_id,
                      b.grant_generation::bigint AS "grant_generation?"
               FROM checklist.auth_challenges c
               JOIN checklist.identity_challenge_bindings b ON b.challenge_id = c.id
               WHERE c.id=$1 AND c.issuer_id IS NOT DISTINCT FROM $2
                 AND c.used_at IS NULL AND c.expires_at > clock_timestamp()
                 AND b.incarnation=$3 AND b.authority_epoch=$4 AND b.origin=$5
               FOR UPDATE OF c"#,
            id, issuer, self.primary.identity().incarnation, epoch, self.origin.as_str(),
        ).fetch_optional(db).await?.ok_or(Error::Unauthorized)
    }

    pub fn bound_envelope(
        &self,
        row: &ChallengeRow,
        id: Uuid,
        spec: &ChallengeSpec<'_>,
        command_id: Uuid,
    ) -> Result<Envelope, Error> {
        if row.authority_epoch != spec.epoch
            || row.purpose != spec.purpose
            || row.method != spec.method
            || row.issuer_generation != spec.generation
            || row.binding_digest != spec.digest.as_bytes()
            || row.project_id.as_deref() != spec.project
            || row.grant_generation != spec.grant_generation
            || row.enrollment_id != spec.enrollment.map(|(id, _)| id)
            || row.command_id != spec.command_id
            || command_id.is_nil()
        {
            return Err(Error::Unauthorized);
        }
        Ok(Envelope {
            v: 1,
            purpose: row.purpose.clone(),
            server_id: self.primary.identity().server_id,
            incarnation: row.incarnation,
            origin: row.origin.clone(),
            issuer_id: spec.issuer_id.to_owned(),
            issuer_generation: row.issuer_generation.to_string(),
            challenge_id: id,
            challenge_nonce: encode_secret(&row.nonce),
            expires_at: row
                .expires_at
                .format(&Rfc3339)
                .map_err(|_| Error::Conflict)?,
            method: row.method.clone(),
            project_id: row.project_id.clone(),
            command_id,
            payload_sha256: spec.digest,
        })
    }
}

pub async fn consume(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
    let affected = sqlx::query!(
        "UPDATE checklist.auth_challenges SET used_at=clock_timestamp()
         WHERE id=$1 AND used_at IS NULL AND expires_at > clock_timestamp()",
        id,
    )
    .execute(db)
    .await?
    .rows_affected();
    if affected != 1 {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

pub fn envelope_json(envelope: &Envelope) -> Result<Value, Error> {
    json(envelope)
}

async fn insert_challenge(
    db: &mut PgConnection,
    id: Uuid,
    spec: &ChallengeSpec<'_>,
    nonce: &[u8],
) -> Result<(), Error> {
    let approval_id = spec.enrollment.map(|(id, _)| id);
    let approval_purpose = spec.enrollment.map(|(_, purpose)| purpose);
    sqlx::query!(
        "INSERT INTO checklist.auth_challenges
             (id,issuer_id,purpose,binding_digest,enrollment_id,enrollment_purpose,nonce,expires_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        id,
        spec.issuer_exists.then_some(spec.issuer_id),
        spec.purpose,
        &spec.digest.as_bytes()[..],
        approval_id,
        approval_purpose,
        &nonce[..],
        spec.expires,
    )
    .execute(&mut *db)
    .await?;
    Ok(())
}
