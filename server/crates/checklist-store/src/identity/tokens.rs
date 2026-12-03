use super::challenges::{ChallengeSpec, TOKEN_REFRESH, consume};
use super::pairing::{current_key, live_issuer};
use super::{AuthError, Challenge, IdentityService, now, secret};
use crate::admission::{Caller, IssuerKind};
use crate::base::{Error, Lane};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, KeyPurpose, Signature, decode_secret, encode_secret,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

const REFRESH_METHOD: &str = "POST /v1/auth/token/refresh";

#[derive(Serialize)]
pub struct Credentials {
    pub issuer_id: String,
    pub issuer_generation: String,
    pub audience: Audience,
    pub access_token: String,
    pub refresh_token: String,
    pub expires_in: u16,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum TokenKind {
    Access,
    Refresh,
}

impl TokenKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Access => "access",
            Self::Refresh => "refresh",
        }
    }
}

struct Presented {
    audience: Audience,
    kind: TokenKind,
    id: Uuid,
    secret: [u8; 32],
}

impl Presented {
    fn parse(wire: &str, expected: TokenKind) -> Result<Self, AuthError> {
        let mut parts = wire.split('.');
        let audience = match parts.next() {
            Some("owner") => Audience::Owner,
            Some("machine") => Audience::Machine,
            Some("agent") => Audience::Agent,
            _ => return Err(AuthError::Unauthenticated),
        };
        let kind = parts.next();
        let id = parts.next().ok_or(AuthError::Unauthenticated)?;
        let secret = parts.next().ok_or(AuthError::Unauthenticated)?;
        let parsed_id = Uuid::parse_str(id).map_err(|_| AuthError::Unauthenticated)?;
        if kind != Some(expected.as_str()) || id != parsed_id.to_string() || parts.next().is_some()
        {
            return Err(AuthError::Unauthenticated);
        }
        Ok(Self {
            audience,
            kind: expected,
            id: parsed_id,
            secret: decode_secret(secret).map_err(|_| AuthError::Unauthenticated)?,
        })
    }

    fn purpose(&self) -> String {
        format!("token:{}:{}", self.audience.as_str(), self.kind.as_str())
    }

    fn wire(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            self.audience.as_str(),
            self.kind.as_str(),
            self.id,
            encode_secret(&self.secret)
        )
    }
}

#[derive(Clone)]
pub struct Subject {
    pub(crate) audience: Audience,
    pub(crate) id: String,
    pub(crate) principal: String,
    pub(crate) generation: i64,
    pub(crate) epoch: i64,
}

impl Subject {
    pub fn audience(&self) -> Audience {
        self.audience
    }

    pub fn issuer_id(&self) -> &str {
        &self.id
    }

    pub fn generation(&self) -> i64 {
        self.generation
    }

    pub(super) fn caller(&self) -> Caller<'_> {
        let kind = match self.audience {
            Audience::Owner => IssuerKind::OwnerDevice,
            Audience::Agent => IssuerKind::AgentSession,
            Audience::Machine => IssuerKind::Machine,
        };
        Caller::Issuer {
            principal: &self.principal,
            id: &self.id,
            kind,
            generation: self.generation,
            authority_epoch: self.epoch,
        }
    }
}

struct TokenRow {
    issuer_id: String,
    family_id: Uuid,
    issuer_generation: i64,
    audience: String,
    kind: String,
    verifier: Vec<u8>,
    verifier_version: i32,
    used_at: Option<OffsetDateTime>,
    revoked_at: Option<OffsetDateTime>,
    absolute_expires_at: OffsetDateTime,
    unexpired: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RefreshFinish {
    pub challenge_id: Uuid,
    pub command_id: Uuid,
    pub signature: Signature,
    /// A current attestation over the identical persisted native binding.
    pub binding: Option<BrokerBinding>,
}

impl IdentityService {
    pub async fn authenticate(
        &self,
        access: &str,
        audience: Audience,
    ) -> Result<Subject, AuthError> {
        let (mut tx, installation) = self.store.begin(Lane::Read).await?;
        let subject = self
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        tx.commit().await?;
        Ok(subject)
    }

    pub(crate) async fn check_access(
        &self,
        db: &mut PgConnection,
        access: &str,
        audience: Audience,
        epoch: i64,
    ) -> Result<Subject, AuthError> {
        let token = Presented::parse(access, TokenKind::Access)?;
        let first = self.lookup_token(db, &token).await?;
        let issuer = live_issuer(db, &first.issuer_id, false)
            .await
            .map_err(AuthError::credential)?;
        if issuer.kind != token.audience.issuer_kind()
            || issuer.generation != first.issuer_generation
        {
            return Err(AuthError::Unauthenticated);
        }
        if token.audience == Audience::Agent {
            super::broker::verify_broker_session(db, &first.issuer_id, issuer.generation, None)
                .await
                .map_err(AuthError::credential)?;
        }
        self.lock_family(db, first.family_id, &first.issuer_id, epoch, false)
            .await?;
        let current = self.lookup_token(db, &token).await?;
        if !current.unexpired || current.used_at.is_some() || current.revoked_at.is_some() {
            return Err(AuthError::Unauthenticated);
        }
        if token.audience != audience {
            return Err(Error::Unauthorized.into());
        }
        Ok(Subject {
            audience,
            id: first.issuer_id,
            principal: issuer.principal,
            generation: issuer.generation,
            epoch,
        })
    }

    pub async fn refresh_challenge(&self, refresh: &str) -> Result<Challenge, AuthError> {
        let token = Presented::parse(refresh, TokenKind::Refresh)?;
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let (row, binding) = self.lock_refresh(&mut tx, &token, epoch).await?;
        if row.used_at.is_some() {
            fence_family(&mut tx, row.family_id).await?;
            tx.commit().await?;
            return Err(AuthError::Unauthenticated);
        }
        if !row.unexpired || row.revoked_at.is_some() {
            return Err(AuthError::Unauthenticated);
        }
        let spec = refresh_spec(&row, &token, epoch, binding.as_ref(), now(&mut tx).await?)?;
        let challenge = self.new_challenge(&mut tx, spec).await?;
        tx.commit().await?;
        Ok(challenge)
    }

    pub async fn finish_refresh(
        &self,
        refresh: &str,
        request: RefreshFinish,
    ) -> Result<Credentials, AuthError> {
        let token = Presented::parse(refresh, TokenKind::Refresh)?;
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let (row, binding) = self.lock_refresh(&mut tx, &token, epoch).await?;
        if row.used_at.is_some() {
            fence_family(&mut tx, row.family_id).await?;
            tx.commit().await?;
            return Err(AuthError::Unauthenticated);
        }
        if !row.unexpired || row.revoked_at.is_some() {
            return Err(AuthError::Unauthenticated);
        }
        if request.binding != binding {
            return Err(Error::Unauthorized.into());
        }
        let timestamp = now(&mut tx).await?;
        let spec = refresh_spec(&row, &token, epoch, binding.as_ref(), timestamp)?;
        let challenge = self
            .challenge_row(&mut tx, request.challenge_id, epoch, Some(&row.issuer_id))
            .await?;
        let envelope =
            self.bound_envelope(&challenge, request.challenge_id, &spec, request.command_id)?;
        match token.audience {
            Audience::Owner => {
                let signing = current_key(
                    &mut tx,
                    &row.issuer_id,
                    row.issuer_generation,
                    KeyPurpose::OwnerSigning,
                )
                .await?;
                if signing.verify(&envelope, &request.signature).is_err() {
                    let transport = current_key(
                        &mut tx,
                        &row.issuer_id,
                        row.issuer_generation,
                        KeyPurpose::OwnerTransport,
                    )
                    .await?;
                    transport
                        .verify(&envelope, &request.signature)
                        .map_err(|_| Error::Unauthorized)?;
                }
            }
            Audience::Machine => {
                current_key(
                    &mut tx,
                    &row.issuer_id,
                    row.issuer_generation,
                    KeyPurpose::MachineAttestation,
                )
                .await?
                .verify(&envelope, &request.signature)
                .map_err(|_| Error::Unauthorized)?;
            }
            Audience::Agent => {
                let binding = binding.as_ref().ok_or(Error::Unauthorized)?;
                super::broker::verify_agent_refresh(
                    &mut tx,
                    &row.issuer_id,
                    binding,
                    &envelope,
                    &request.signature,
                )
                .await?;
            }
        }
        consume(&mut tx, request.challenge_id).await?;
        let consumed = sqlx::query!(
            "UPDATE checklist.auth_tokens SET used_at=clock_timestamp()
             WHERE id=$1 AND used_at IS NULL AND revoked_at IS NULL AND expires_at > clock_timestamp()",
            token.id,
        ).execute(&mut *tx).await?.rows_affected();
        if consumed != 1 {
            return Err(AuthError::Unauthenticated);
        }
        sqlx::query!(
            "UPDATE checklist.auth_tokens SET revoked_at=clock_timestamp()
             WHERE family_id=$1 AND kind='access' AND revoked_at IS NULL",
            row.family_id,
        )
        .execute(&mut *tx)
        .await?;
        let result = self
            .issue_pair(
                &mut tx,
                Issue {
                    audience: token.audience,
                    issuer: &row.issuer_id,
                    generation: row.issuer_generation,
                    family: row.family_id,
                    now: timestamp,
                    absolute: row.absolute_expires_at,
                },
            )
            .await?;
        tx.commit().await?;
        Ok(result)
    }

    async fn lock_refresh(
        &self,
        db: &mut PgConnection,
        token: &Presented,
        epoch: i64,
    ) -> Result<(TokenRow, Option<BrokerBinding>), AuthError> {
        let first = self.lookup_token(db, token).await?;
        let issuer = live_issuer(db, &first.issuer_id, false)
            .await
            .map_err(AuthError::credential)?;
        if issuer.kind != token.audience.issuer_kind()
            || issuer.generation != first.issuer_generation
        {
            return Err(AuthError::Unauthenticated);
        }
        let binding = if token.audience == Audience::Agent {
            Some(
                super::broker::verify_broker_session(db, &first.issuer_id, issuer.generation, None)
                    .await
                    .map_err(AuthError::credential)?,
            )
        } else {
            None
        };
        self.lock_family(db, first.family_id, &first.issuer_id, epoch, true)
            .await?;
        Ok((self.lookup_token(db, token).await?, binding))
    }

    async fn lookup_token(
        &self,
        db: &mut PgConnection,
        token: &Presented,
    ) -> Result<TokenRow, AuthError> {
        let row = sqlx::query_as!(
            TokenRow,
            r#"SELECT issuer_id::text AS "issuer_id!", family_id,
                      issuer_generation::bigint AS "issuer_generation!", audience, kind,
                      verifier::bytea AS "verifier!", verifier_version, used_at, revoked_at,
                      absolute_expires_at,
                      (expires_at>clock_timestamp() AND absolute_expires_at>clock_timestamp()) AS "unexpired!"
               FROM checklist.auth_tokens WHERE id=$1"#,
            token.id
        ).fetch_optional(db).await?.ok_or(AuthError::Unauthenticated)?;
        if row.audience != token.audience.as_str() || row.kind != token.kind.as_str() {
            return Err(AuthError::Unauthenticated);
        }
        self.check_verifier(
            &token.purpose(),
            token.id,
            &token.secret,
            row.verifier_version,
            &row.verifier,
        )
        .map_err(AuthError::credential)?;
        Ok(row)
    }

    async fn lock_family(
        &self,
        db: &mut PgConnection,
        id: Uuid,
        issuer: &str,
        epoch: i64,
        exclusive: bool,
    ) -> Result<(), AuthError> {
        let incarnation = self.store.identity().incarnation;
        let allowed = if exclusive {
            sqlx::query_scalar!(
                "SELECT id FROM checklist.identity_token_families
                 WHERE id=$1 AND issuer_id=$2 AND incarnation=$3 AND authority_epoch=$4 AND revoked_at IS NULL
                 FOR UPDATE",
                id, issuer, incarnation, epoch,
            ).fetch_optional(db).await?
        } else {
            sqlx::query_scalar!(
                "SELECT id FROM checklist.identity_token_families
                 WHERE id=$1 AND issuer_id=$2 AND incarnation=$3 AND authority_epoch=$4 AND revoked_at IS NULL
                 FOR SHARE",
                id, issuer, incarnation, epoch,
            ).fetch_optional(db).await?
        };
        allowed.ok_or(AuthError::Unauthenticated)?;
        Ok(())
    }

    pub(super) async fn issue_family(
        &self,
        db: &mut PgConnection,
        epoch: i64,
        audience: Audience,
        issuer: &str,
        generation: i64,
    ) -> Result<Credentials, Error> {
        let family = Uuid::new_v4();
        sqlx::query!(
            "INSERT INTO checklist.identity_token_families(id,issuer_id,incarnation,authority_epoch)
             VALUES ($1,$2,$3,$4)",
            family, issuer, self.store.identity().incarnation, epoch,
        )
        .execute(&mut *db)
        .await?;
        let timestamp = now(db).await?;
        let days = if audience == Audience::Agent { 30 } else { 90 };
        self.issue_pair(
            db,
            Issue {
                audience,
                issuer,
                generation,
                family,
                now: timestamp,
                absolute: timestamp + Duration::days(days),
            },
        )
        .await
    }

    async fn issue_pair(
        &self,
        db: &mut PgConnection,
        issue: Issue<'_>,
    ) -> Result<Credentials, Error> {
        let idle_days = if issue.audience == Audience::Agent {
            7
        } else {
            30
        };
        let access = (issue.now + Duration::minutes(10)).min(issue.absolute);
        let refresh = (issue.now + Duration::days(idle_days)).min(issue.absolute);
        if access <= issue.now || refresh <= issue.now {
            return Err(Error::Unauthorized);
        }
        Ok(Credentials {
            issuer_id: issue.issuer.to_owned(),
            issuer_generation: issue.generation.to_string(),
            audience: issue.audience,
            access_token: self
                .issue_token(db, &issue, TokenKind::Access, access)
                .await?,
            refresh_token: self
                .issue_token(db, &issue, TokenKind::Refresh, refresh)
                .await?,
            expires_in: (access - issue.now)
                .whole_seconds()
                .try_into()
                .map_err(|_| Error::Conflict)?,
        })
    }

    async fn issue_token(
        &self,
        db: &mut PgConnection,
        issue: &Issue<'_>,
        kind: TokenKind,
        expires: OffsetDateTime,
    ) -> Result<String, Error> {
        let token = Presented {
            audience: issue.audience,
            kind,
            id: Uuid::new_v4(),
            secret: secret()?,
        };
        let verifier = self.seal(&token.purpose(), token.id, &token.secret);
        sqlx::query!(
            "INSERT INTO checklist.auth_tokens
             (id,family_id,issuer_id,issuer_generation,audience,kind,verifier,verifier_version,expires_at,absolute_expires_at)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
            token.id, issue.family, issue.issuer, issue.generation, issue.audience.as_str(),
            kind.as_str(), verifier, self.key_version, expires, issue.absolute,
        ).execute(db).await?;
        Ok(token.wire())
    }
}

struct Issue<'a> {
    audience: Audience,
    issuer: &'a str,
    generation: i64,
    family: Uuid,
    now: OffsetDateTime,
    absolute: OffsetDateTime,
}

fn refresh_spec<'a>(
    row: &'a TokenRow,
    token: &Presented,
    epoch: i64,
    binding: Option<&BrokerBinding>,
    now: OffsetDateTime,
) -> Result<ChallengeSpec<'a>, Error> {
    Ok(ChallengeSpec {
        epoch,
        issuer_id: &row.issuer_id,
        issuer_exists: true,
        generation: row.issuer_generation,
        purpose: TOKEN_REFRESH,
        method: REFRESH_METHOD,
        project: None,
        grant_generation: None,
        command_id: None,
        digest: Digest::canonical(&json!({
            "audience": token.audience, "family_id": row.family_id, "refresh_id": token.id,
            "attested_binding": binding,
        }))?,
        enrollment: None,
        expires: (now
            + Duration::seconds(if token.audience == Audience::Agent {
                60
            } else {
                120
            }))
        .min(row.absolute_expires_at),
    })
}

pub(super) async fn fence_family(db: &mut PgConnection, id: Uuid) -> Result<(), Error> {
    sqlx::query!(
        "UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp() WHERE id=$1 AND revoked_at IS NULL",
        id,
    ).execute(db).await?;
    Ok(())
}
