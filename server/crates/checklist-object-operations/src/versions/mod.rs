//! Managed object identities and the shared ticket/object fence.

pub mod attachment_changes;
pub mod missing;

use crate::backend::{self, BucketNames, Locator, Maintenance, SignedTransfer, Signer, Transfer};
use serde::{Deserialize, Serialize};
use sqlx::PgConnection;
use std::time::Duration;
use time::OffsetDateTime;
use uuid::Uuid;

pub(crate) const MAX_OBJECT_BYTES: u64 = 500 * 1024 * 1024;
pub const MAX_RANGE_BYTES: u64 = 8 * 1024 * 1024;
pub const GRANT_SECONDS: i64 = 300;
// Leave one second of clock/rounding margin beyond the latest possible admission.
pub const HOLD_SECONDS: i64 = GRANT_SECONDS + 15 * 60 + 1;

#[derive(Debug)]
pub enum Error {
    InvalidInput,
    Forbidden,
    Missing,
    Unavailable,
    OriginalUnavailable(String),
    ReferenceRequired,
    Rule(&'static str),
    TooLarge { size: u64, limit: u64 },
    UploadQuota(i64, u64, u64),
    Conflict,
    InFlight,
    AdmissionRequired,
    SourceChanged,
    Store(sqlx::Error),
    Backend(backend::Error),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput => "INVALID_INPUT",
            Self::Forbidden => "FORBIDDEN",
            Self::Missing => "NOT_FOUND",
            Self::Unavailable => "OBJECT_UNAVAILABLE",
            Self::OriginalUnavailable(_) => "ORIGINAL_CLEANED",
            Self::ReferenceRequired => "ATTACHMENT_REFERENCE_REQUIRED",
            Self::Rule(code) => code,
            Self::TooLarge { .. } => "FILE_TOO_LARGE",
            Self::UploadQuota(..) => "UPLOAD_QUOTA_EXCEEDED",
            Self::Conflict => "REVISION_CONFLICT",
            Self::InFlight => "OBJECT_TRANSFER_IN_FLIGHT",
            Self::AdmissionRequired => "COMMAND_ADMISSION_REQUIRED",
            Self::SourceChanged => "SOURCE_CHANGED",
            Self::Store(_) | Self::Backend(_) => "OBJECT_STORE_UNAVAILABLE",
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(value: sqlx::Error) -> Self {
        Self::Store(value)
    }
}

impl From<backend::Error> for Error {
    fn from(value: backend::Error) -> Self {
        Self::Backend(value)
    }
}

/// An already-authenticated API issuer. Agent role/capability checks remain
/// route-specific and are fixed by the registrar, never by client parameters.
#[derive(Clone)]
pub struct Issuer<'a> {
    pub id: &'a str,
    pub owner: bool,
    pub capability: &'static str,
    pub write: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Authority {
    pub principal: String,
    pub issuer_generation: i64,
    pub grant_generation: i64,
    pub epoch: i64,
    pub incarnation: Uuid,
}

impl Issuer<'_> {
    /// Role alternatives share the same capability and permission checks.
    /// Evidence reading and lease release never grant storage administration.
    pub fn roles(&self) -> &'static [&'static str] {
        match self.capability {
            "project_list" => &["worker", "reviewer", "orchestrator"],
            "attachment_read" | "attachment_read_release" => &["worker", "reviewer"],
            "review_evidence_add" => &["reviewer"],
            _ => &["worker"],
        }
    }

    async fn role(&self, db: &mut PgConnection) -> Result<&'static str, Error> {
        let roles = self.roles();
        if self.owner {
            return Ok(roles[0]);
        }
        let query = sqlx::query_as(include_str!("full_roles.sql")).bind(self.id);
        let (attested, full): (serde_json::Value, bool) =
            query.fetch_optional(db).await?.ok_or(Error::Forbidden)?;
        if full {
            // Every listed role is an agent role; see full_roles.sql.
            return Ok("worker");
        }
        roles
            .iter()
            .copied()
            .find(|role| {
                attested
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item.as_str() == Some(*role)))
            })
            .ok_or(Error::Forbidden)
    }

    pub async fn lock(&self, db: &mut PgConnection, project: &str) -> Result<Authority, Error> {
        let role = self.role(db).await?;
        let (principal, issuer_generation, grant_generation, epoch, incarnation) = sqlx::query_as(
            "SELECT principal,issuer_generation,grant_generation,epoch,incarnation
             FROM checklist.object_authority($1,$2,$3,$4,$5,$6)",
        )
        .bind(self.id)
        .bind(project)
        .bind(self.owner)
        .bind(role)
        .bind(self.capability)
        .bind(self.write)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Forbidden)?;
        if self.role(db).await? != role {
            return Err(Error::Forbidden);
        }
        Ok(Authority {
            principal,
            issuer_generation,
            grant_generation,
            epoch,
            incarnation,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Attachment,
    Evidence,
    Media,
    ProjectIcon,
    ProjectImport,
    SourceCapture,
}

impl Kind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Attachment => "attachment",
            Self::Evidence => "evidence",
            Self::Media => "media",
            Self::ProjectIcon => "project_icon",
            Self::ProjectImport => "project_import",
            Self::SourceCapture => "source_capture",
        }
    }

    pub fn max_bytes(self) -> u64 {
        match self {
            Self::ProjectIcon => 5 * 1024 * 1024,
            Self::SourceCapture => 1024 * 1024 * 1024,
            _ => MAX_OBJECT_BYTES,
        }
    }

    pub(crate) fn valid_scope(self, ticket: Option<&str>, issuer: &Issuer<'_>) -> bool {
        match self {
            Self::Attachment | Self::Evidence | Self::SourceCapture => ticket.is_some(),
            Self::ProjectIcon => {
                ticket.is_none() && (issuer.owner || issuer.capability == "project_icon_import")
            }
            Self::ProjectImport => ticket.is_none(),
            Self::Media => true,
        }
    }
}

/// A deployment must supply a signer for its qualified edge origin. Without
/// one the metadata operations work and all new byte capabilities fail closed.
pub struct Objects {
    pub(crate) buckets: BucketNames,
    pub(crate) maintenance: Maintenance,
    pub(crate) signer: Option<Signer>,
}

impl Objects {
    pub fn new(
        buckets: BucketNames,
        maintenance: Maintenance,
        qualified_signer: Option<Signer>,
    ) -> Self {
        Self {
            buckets,
            maintenance,
            signer: qualified_signer,
        }
    }

    pub fn maintenance(&self) -> &Maintenance {
        &self.maintenance
    }

    pub(crate) fn require_signer(&self) -> Result<&Signer, Error> {
        self.signer
            .as_ref()
            .ok_or(Error::Backend(backend::Error::InvalidConfiguration))
    }

    pub(crate) fn final_key(
        &self,
        project: &str,
        ticket: Option<&str>,
        kind: Kind,
        version: (Uuid, i64),
        name: &str,
    ) -> Result<Locator, Error> {
        let (series, version) = version;
        if project.contains('/') || ticket.is_some_and(|id| id.contains('/')) || name.contains('/')
        {
            return Err(Error::InvalidInput);
        }
        let scope = match ticket {
            Some(ticket) => format!("projects/{project}/tickets/{ticket}"),
            None => format!("projects/{project}/shared"),
        };
        let key = format!("{scope}/{}/{series}/v{version}/{name}", kind.as_str());
        Locator::new(self.buckets.managed(), &key).map_err(|_| Error::InvalidInput)
    }

    /// Sign a transfer after its authority, object and reservation are locked.
    pub async fn sign(
        &self,
        db: &mut PgConnection,
        grant: Grant<'_>,
    ) -> Result<Option<(SignedTransfer, String)>, Error> {
        let id = Uuid::new_v4();
        let now: OffsetDateTime = sqlx::query_scalar("SELECT clock_timestamp()")
            .fetch_one(&mut *db)
            .await?;
        let seconds = (grant.latest - now).whole_seconds().min(GRANT_SECONDS);
        if seconds < 1 {
            return Ok(None);
        }
        let mut signed = self
            .require_signer()?
            .sign(
                id,
                grant.authority.epoch,
                grant.locator,
                grant.transfer,
                Duration::from_secs(seconds as u64),
            )
            .await?;
        if !grant.issuer.owner {
            // object_authority holds the broker attestation row FOR SHARE until
            // this transaction ends. The role used for authorization therefore
            // cannot change before it is bound into this transfer grant.
            signed.binding.agent_scope = Some(backend::AgentScope {
                role: grant.issuer.role(db).await?.into(),
                capability: grant.issuer.capability.into(),
            });
        }
        let expires = now + time::Duration::seconds(seconds);
        let (method, from, to) = match grant.transfer {
            Transfer::Get { range } => (
                "GET",
                range.map(|r| r.start() as i64),
                range.map(|r| r.end() as i64),
            ),
            Transfer::Put { .. } => ("PUT", None, None),
        };
        let binding = serde_json::to_value(&signed.binding).expect("serializable grant binding");
        let scope = grant_scope(
            grant.authority,
            grant.issuer.id,
            grant.object,
            (method, from, to),
        );
        sqlx::query(
            "INSERT INTO checklist.transfer_grants
             (id,object_id,method,source_scope,generation,locator,expected_bytes,range_from,range_to,
              hold_id,upload_id,created_at,expires_at,issuer_id,issuer_generation)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15)",
        )
        .bind(id).bind(grant.object).bind(method).bind(scope.as_ref())
        .bind(grant.authority.grant_generation).bind(binding).bind(grant.bytes as i64)
        .bind(from).bind(to).bind(grant.hold).bind(grant.upload)
        .bind(now).bind(expires).bind(grant.issuer.id).bind(grant.authority.issuer_generation)
        .execute(db).await?;
        Ok(Some((signed, timestamp(expires))))
    }
}

fn grant_scope(
    authority: &Authority,
    issuer: &str,
    object: Uuid,
    range: (&str, Option<i64>, Option<i64>),
) -> ring::digest::Digest {
    let (method, from, to) = range;
    ring::digest::digest(
        &ring::digest::SHA256,
        &serde_json::to_vec(&(
            authority.incarnation,
            authority.epoch,
            issuer,
            authority.issuer_generation,
            authority.grant_generation,
            object,
            method,
            from,
            to,
        ))
        .expect("serializable scope"),
    )
}

pub struct Grant<'a> {
    pub issuer: &'a Issuer<'a>,
    pub authority: &'a Authority,
    pub object: Uuid,
    pub hold: Option<&'a str>,
    pub upload: Option<Uuid>,
    pub locator: Locator,
    pub transfer: Transfer,
    pub bytes: u64,
    pub latest: OffsetDateTime,
}

pub(crate) fn timestamp(value: OffsetDateTime) -> String {
    value
        .format(&time::format_description::well_known::Rfc3339)
        .expect("current UTC time")
}

pub fn hash_text(digest: &[u8]) -> String {
    use std::fmt::Write;
    digest.iter().fold(String::with_capacity(digest.len() * 2), |mut text, byte| {
        write!(text, "{byte:02x}").expect("write to string");
        text
    })
}

pub fn hash_bytes(digest: &str) -> Result<[u8; 32], Error> {
    if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(Error::InvalidInput);
    }
    let mut bytes = [0; 32];
    for (i, value) in bytes.iter_mut().enumerate() {
        *value = u8::from_str_radix(&digest[i * 2..i * 2 + 2], 16).map_err(|_| Error::InvalidInput)?;
    }
    Ok(bytes)
}

pub async fn lock_series(db: &mut PgConnection, series: Uuid) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 43404))")
        .bind(series.to_string()).execute(db).await?;
    Ok(())
}

pub async fn try_lock_series(db: &mut PgConnection, series: Uuid) -> Result<bool, Error> {
    Ok(sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtextextended($1, 43404))")
        .bind(series.to_string()).fetch_one(db).await?)
}

/// Acquire the ticket side of the cleanup/read/publication fence first.
pub async fn lock_ticket(
    db: &mut PgConnection,
    project: &str,
    ticket: Option<&str>,
) -> Result<Option<i64>, Error> {
    let Some(ticket) = ticket else { return Ok(None); };
    let revision = sqlx::query_scalar::<_, i64>(
        "SELECT revision::bigint FROM checklist.tickets
         WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed FOR SHARE",
    )
    .bind(project).bind(ticket).fetch_optional(db).await?.ok_or(Error::Missing)?;
    Ok(Some(revision))
}

/// Inspect a destructive admission while holding the object's row lock.
pub async fn removing(db: &mut PgConnection, object: Uuid) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.object_removal_intents WHERE object_id=$1 AND state='admitted')",
    ).bind(object).fetch_one(db).await?)
}
