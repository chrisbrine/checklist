//! Private move operator. A destination stays fenced until its exact capture
//! has been staged, projected, independently verified and explicitly approved.

mod budget;
mod bundle;
mod files;
mod identity;
mod objects;
mod operator;
mod project;
mod proof;
mod restore;
mod stage;

pub use identity::{IdentityLink, LinkIssuer, WorkerLineage};
pub use objects::ImportStorage;
pub use operator::run_private_operator;
pub use proof::{CaptureProof, CutoverApproval, IndependentVerification, Signed};
pub use restore::{RestoreVerification, fence_restored_application};

use bundle::Bundle;
use ring::digest::{Context, SHA256};
use serde::{Serialize, de::DeserializeOwned};
use sqlx::{PgPool, Postgres, Transaction};
use std::{fmt, io, path::Path};
use uuid::Uuid;

pub type Digest = [u8; 32];
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    Invalid(&'static str),
    Conflict(&'static str),
    Unproved(&'static str),
    Fenced,
    Io(io::ErrorKind),
    Database(Option<String>),
    ProjectionDatabase {
        step: &'static str,
        sqlstate: Option<String>,
    },
    Objects,
    ObjectStep {
        step: &'static str,
        reason: &'static str,
    },
    StagingBudget,
}

impl fmt::Display for Error {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(reason) => write!(out, "invalid move input ({reason})"),
            Self::Conflict(reason) => write!(out, "move conflict ({reason})"),
            Self::Unproved(reason) => write!(out, "move proof required ({reason})"),
            Self::Fenced => out.write_str("destination admission is fenced"),
            Self::Io(kind) => write!(out, "unable to read the private bundle ({kind})"),
            Self::Database(code) => write!(
                out,
                "destination transaction failed ({})",
                code.as_deref().unwrap_or("driver")
            ),
            Self::ProjectionDatabase { step, sqlstate } => write!(
                out,
                "destination {step} projection failed ({})",
                sqlstate.as_deref().unwrap_or("driver")
            ),
            Self::Objects => out.write_str("unable to verify destination object bytes"),
            Self::ObjectStep { step, reason } => {
                write!(out, "destination object {step} failed ({reason})")
            }
            Self::StagingBudget => out.write_str("staging byte budget would be exhausted"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    fn at(self, step: &'static str) -> Self {
        match self {
            Self::Database(sqlstate) => Self::ProjectionDatabase { step, sqlstate },
            other => other,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        let state = error
            .as_database_error()
            .and_then(|e| e.code())
            .map(|c| c.into_owned());
        if state.as_deref() == Some("23505") {
            return Self::Conflict("duplicate source identity or destination receipt");
        }
        Self::Database(state)
    }
}

impl From<checklist_store_core::Error> for Error {
    fn from(error: checklist_store_core::Error) -> Self {
        match error {
            checklist_store_core::Error::Fenced
            | checklist_store_core::Error::ContinuityUnproved => Self::Fenced,
            other => Self::Database(other.sqlstate().map(str::to_owned)),
        }
    }
}

impl From<checklist_object_recovery::backups::Error> for Error {
    fn from(_: checklist_object_recovery::backups::Error) -> Self {
        Self::Objects
    }
}

fn parse<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    serde_json::from_slice(bytes).map_err(|_| Error::Invalid("malformed JSON"))
}

fn canonical(value: &impl Serialize) -> Result<Vec<u8>> {
    serde_jcs::to_vec(value).map_err(|_| Error::Invalid("noncanonical JSON value"))
}

pub fn digest(bytes: &[u8]) -> Digest {
    ring::digest::digest(&SHA256, bytes)
        .as_ref()
        .try_into()
        .expect("SHA-256 length")
}

fn finish(hash: Context) -> Digest {
    hash.finish().as_ref().try_into().expect("SHA-256 length")
}

pub fn digest_text(input: &str) -> Result<Digest> {
    let mut bytes = [0; 32];
    let mut pairs = input.as_bytes().chunks_exact(2);
    if pairs.len() != bytes.len() || !pairs.remainder().is_empty() {
        return Err(Error::Invalid("SHA-256"));
    }
    for (value, pair) in bytes.iter_mut().zip(&mut pairs) {
        let digit = |b| match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            _ => Err(Error::Invalid("SHA-256")),
        };
        *value = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    Ok(bytes)
}

pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut value = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(value, "{byte:02x}").expect("write to string");
    }
    value
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub server: Uuid,
    pub incarnation: Uuid,
    pub build: Digest,
}

pub struct ApprovedBundle<'a> {
    pub path: &'a Path,
    pub manifest_digest: Digest,
}

/// Holds no source write handle. Constructors and methods belong to the
/// private operator path. Do not expose them through ordinary application RPC.
pub struct Importer {
    pool: PgPool,
    objects: ImportStorage,
    destination: Destination,
    bundle: Bundle,
    fence: proof::SourceFence,
    capture_manifest: Digest,
    staging_budget: i64,
}

impl Importer {
    pub fn open(
        pool: PgPool,
        objects: ImportStorage,
        destination: Destination,
        approved: ApprovedBundle<'_>,
        capture: CaptureProof<'_>,
        staging_budget: i64,
    ) -> Result<Self> {
        let bundle = Bundle::open(approved.path, approved.manifest_digest)?;
        if bundle.incarnation == destination.incarnation || destination.build == [0; 32] {
            return Err(Error::Unproved("fresh destination with a pinned build"));
        }
        if staging_budget <= 0 {
            return Err(Error::StagingBudget);
        }
        let (fence, capture_manifest) = proof::SourceFence::prove(capture, &bundle)?;
        Ok(Self {
            pool,
            objects,
            destination,
            bundle,
            fence,
            capture_manifest,
            staging_budget,
        })
    }

    pub fn snapshot(&self) -> Digest {
        self.bundle.snapshot
    }

    pub async fn stage(&self) -> Result<()> {
        let move_lock = self.lock_move().await?;
        let result = self.stage_all().await;
        move_lock.release_now().await?;
        result
    }

    async fn stage_all(&self) -> Result<()> {
        self.pin().await?;
        self.verify_namespace(true).await?;
        for family in &self.bundle.families {
            if let Some(path) = &family.path {
                self.stage_stream(family, &self.bundle.files[path]).await?;
            }
        }
        for blob in self
            .bundle
            .files
            .values()
            .filter(|blob| blob.path.starts_with("managed/"))
        {
            self.stage_object(blob).await?;
        }
        Ok(())
    }

    async fn lock_move(
        &self,
    ) -> Result<sqlx::postgres::PgAdvisoryLockGuard<sqlx::pool::PoolConnection<Postgres>>> {
        // Serialize operator work before taking the admission lock in a short
        // transaction. No database transaction is held during Garage I/O.
        let lock = sqlx::postgres::PgAdvisoryLock::new("checklist move importer");
        let conn = self.pool.acquire().await?;
        match lock.try_acquire(conn).await? {
            sqlx::Either::Left(guard) => Ok(guard),
            sqlx::Either::Right(_) => Err(Error::Conflict("move already in progress")),
        }
    }

    async fn begin(&self) -> Result<(Transaction<'static, Postgres>, String)> {
        let mut tx = checklist_store_core::begin_exclusive(&self.pool).await?;
        sqlx::raw_sql("SET LOCAL lock_timeout = '5s'; SET LOCAL statement_timeout = '20min'")
            .execute(&mut *tx)
            .await?;
        let mode = sqlx::query_scalar(
            "SELECT admission_mode FROM checklist.installation
             WHERE server_id=$1 AND incarnation=$2 AND NOT pg_is_in_recovery() FOR UPDATE",
        )
        .bind(self.destination.server)
        .bind(self.destination.incarnation)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::Fenced)?;
        Ok((tx, mode))
    }

    async fn require_capture(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        let matched: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM checklist.move_import
             WHERE target_incarnation=$1 AND source_incarnation=$2 AND source_snapshot=$3
               AND source_fence=$4 AND manifest_digest=$5 AND target_build=$6 AND bucket=$7
               AND source_fence_digest=$8 AND source_capture_manifest=$9 AND object_namespace=$10
               AND staging_budget=$11)",
        )
        .bind(self.destination.incarnation)
        .bind(self.bundle.incarnation)
        .bind(&self.bundle.snapshot[..])
        .bind(self.bundle.fence)
        .bind(&self.bundle.manifest[..])
        .bind(&self.destination.build[..])
        .bind(self.objects.exact.bucket())
        .bind(&self.fence.exact[..])
        .bind(&self.capture_manifest[..])
        .bind(&self.objects.namespace[..])
        .bind(self.staging_budget)
        .fetch_one(&mut **tx)
        .await?;
        if !matched {
            return Err(Error::Conflict(
                "capture, build, destination or object namespace",
            ));
        }
        Ok(())
    }
}
