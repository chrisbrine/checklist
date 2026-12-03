//! Migrations and the primary's transaction admission fence.

pub mod postgres;
mod promotion;

use crate::admission::AdmissionKey;
use sqlx::{PgConnection, PgPool, Postgres, Transaction};
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use uuid::Uuid;

pub use promotion::{CutoverProof, RecoveryFence, RollbackDecision};
pub(crate) use promotion::{mark_external, mark_semantic};

// Distinct from domain, record-order and event-clock locks. Consumers of the
// admission fence must use this key for writes that enter through other lanes.
const ADMISSION_LOCK: i64 = 0x434c_4144_4d49_5401;

#[derive(Debug)]
pub enum Error {
    InvalidInput,
    Unauthorized,
    OwnerProofRefused,
    ReceiptUnavailable {
        command_id: String,
        cause: Box<Error>,
    },
    NotFound,
    AdmissionRequired,
    IdempotencyConflict,
    ResultExpired,
    Fenced,
    ContinuityUnproved,
    CursorReset,
    RetentionUnproved,
    CleanupBackupRequired,
    LeaseLost,
    EffectRequiresReconciliation,
    Conflict,
    Database(Option<SqlState>),
    Migration(Option<SqlState>),
}

/// A diagnostic code with no server message, query or bound data attached.
pub struct SqlState([u8; 5]);

impl SqlState {
    fn from_error(error: &sqlx::Error) -> Option<Self> {
        let code = error.as_database_error()?.code()?;
        let bytes: [u8; 5] = code.as_bytes().try_into().ok()?;
        bytes
            .iter()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            .then_some(Self(bytes))
    }

    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).expect("SQLSTATE is ASCII")
    }
}

impl fmt::Debug for SqlState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.as_str().fmt(formatter)
    }
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::InvalidInput => "INVALID_INPUT",
            Self::Unauthorized => "FORBIDDEN",
            Self::OwnerProofRefused => "OWNER_PROOF_REFUSED",
            Self::ReceiptUnavailable { .. } => "RECEIPT_UNAVAILABLE",
            Self::NotFound => "NOT_FOUND",
            Self::AdmissionRequired => "COMMAND_ADMISSION_REQUIRED",
            Self::IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
            Self::ResultExpired => "COMMAND_RESULT_EXPIRED",
            Self::Fenced => "STORE_FENCED",
            Self::ContinuityUnproved => "STORE_CONTINUITY_UNPROVED",
            Self::CursorReset => "CURSOR_RESET",
            Self::RetentionUnproved => "RETENTION_UNPROVED",
            Self::CleanupBackupRequired => "BACKUP_PROOF_REQUIRED",
            Self::LeaseLost => "LEASE_LOST",
            Self::EffectRequiresReconciliation => "EFFECT_REQUIRES_RECONCILIATION",
            Self::Conflict => "CONFLICT",
            Self::Database(_) | Self::Migration(_) => "STORE_UNAVAILABLE",
        }
    }

    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Self::Database(state) | Self::Migration(state) => state.as_ref().map(SqlState::as_str),
            Self::ReceiptUnavailable { cause, .. } => cause.sqlstate(),
            _ => None,
        }
    }

    pub fn receipt_unavailable(command_id: &str, cause: Self) -> Self {
        Self::ReceiptUnavailable {
            command_id: command_id.to_owned(),
            cause: Box::new(cause),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for Error {}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(SqlState::from_error(&error))
    }
}

impl From<sqlx::migrate::MigrateError> for Error {
    fn from(error: sqlx::migrate::MigrateError) -> Self {
        use sqlx::migrate::MigrateError::{Execute, ExecuteMigration};
        let state = match error {
            Execute(error) | ExecuteMigration(error, _) => SqlState::from_error(&error),
            _ => None,
        };
        Self::Migration(state)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Identity {
    pub server_id: Uuid,
    pub incarnation: Uuid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InitialMode {
    Importing,
    Writable,
}

impl InitialMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Importing => "importing",
            Self::Writable => "writable",
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Lane {
    Read,
    Snapshot,
    Write,
}

pub(crate) struct Installation {
    pub authority_epoch: i64,
    pub writable: bool,
}

pub struct Store {
    pub(crate) pool: PgPool,
    pub(crate) identity: Identity,
    pub(crate) admission_key: AdmissionKey,
    pub(crate) cache: crate::cache::Cache,
    blocked: AtomicBool,
    pool_begin_count: AtomicU64,
    pool_begin_micros: AtomicU64,
    pool_begin_max_micros: AtomicU64,
}

impl Store {
    /// Bind to the primary already verified by the deployment control plane.
    /// The pool's endpoint must not transparently fail over to another primary.
    pub fn for_verified_primary(
        pool: PgPool,
        identity: Identity,
        admission_key: AdmissionKey,
    ) -> Self {
        Self {
            pool,
            identity,
            admission_key,
            cache: crate::cache::Cache::default(),
            blocked: AtomicBool::new(false),
            pool_begin_count: AtomicU64::new(0),
            pool_begin_micros: AtomicU64::new(0),
            pool_begin_max_micros: AtomicU64::new(0),
        }
    }

    pub fn identity(&self) -> Identity {
        self.identity
    }

    /// Run the embedded forward migration ledger in numeric order.
    pub async fn migrate(pool: &PgPool) -> Result<(), Error> {
        let mut connection = pool.acquire().await?;
        // The baseline changes search_path in the migration transaction.
        // Qualify the existing ledger so the schema and checksum commit together.
        let mut migrator = sqlx::migrate!();
        migrator.dangerous_set_table_name("public._sqlx_migrations");
        // SQLx holds a session advisory lock. Close the session even if a
        // migration fails or this future is cancelled before unlock.
        connection.close_on_drop();
        migrator
            .run_direct(None, &mut *connection, false)
            .await
            .map_err(Error::from)
    }

    /// Initialize only a store with no installation. The caller supplies its
    /// independently recorded server and incarnation identities.
    pub async fn initialize(
        pool: &PgPool,
        identity: Identity,
        mode: InitialMode,
    ) -> Result<(), Error> {
        let mut tx = begin_exclusive(pool).await?;
        sqlx::query!(
            "INSERT INTO checklist.installation (server_id, incarnation, admission_mode)
             VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
            identity.server_id,
            identity.incarnation,
            mode.as_str()
        )
        .execute(&mut *tx)
        .await?;
        check_identity(&mut tx, identity, None).await?;
        sqlx::query!(
            "INSERT INTO checklist.store_removal_fence DEFAULT VALUES ON CONFLICT DO NOTHING"
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Fail closed immediately on a primary discontinuity, independently of
    /// whether the previous database can still be reached to persist a fence.
    pub fn block_primary(&self) {
        self.blocked.store(true, Ordering::Release);
        self.flush_cache();
    }

    pub(crate) async fn begin(
        &self,
        lane: Lane,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.require_primary()?;
        let mut tx = begin_bounded(&self.pool, matches!(lane, Lane::Snapshot), Some(self)).await?;
        sqlx::query!("SELECT pg_advisory_xact_lock_shared($1)", ADMISSION_LOCK)
            .execute(&mut *tx)
            .await?;
        self.admit(tx, lane).await
    }

    /// Take exclusive admission on the current writable primary.
    pub(crate) async fn begin_exclusive_write(
        &self,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.require_primary()?;
        let tx = begin_exclusive(&self.pool).await?;
        self.admit(tx, Lane::Write).await
    }

    async fn admit(
        &self,
        mut tx: Transaction<'static, Postgres>,
        lane: Lane,
    ) -> Result<(Transaction<'static, Postgres>, Installation), Error> {
        self.require_primary()?;
        let installation = check_identity(&mut tx, self.identity, Some(lane)).await;
        if matches!(installation, Err(Error::ContinuityUnproved)) {
            self.block_primary();
        }
        let installation = installation?;
        self.require_primary()?;
        Ok((tx, installation))
    }

    fn require_primary(&self) -> Result<(), Error> {
        if self.blocked.load(Ordering::Acquire) {
            return Err(Error::Fenced);
        }
        Ok(())
    }

    /// Includes SQL BEGIN round-trip as well as checkout from the primary pool.
    pub fn pool_begin_metrics(&self) -> (u64, u64, u64) {
        (
            self.pool_begin_count.load(Ordering::Relaxed),
            self.pool_begin_micros.load(Ordering::Relaxed),
            self.pool_begin_max_micros.load(Ordering::Relaxed),
        )
    }
}

async fn begin_bounded(
    pool: &PgPool,
    snapshot: bool,
    metrics: Option<&Store>,
) -> Result<Transaction<'static, Postgres>, Error> {
    let begin = if snapshot {
        "BEGIN ISOLATION LEVEL REPEATABLE READ"
    } else {
        "BEGIN ISOLATION LEVEL READ COMMITTED"
    };
    let started = std::time::Instant::now();
    let result = pool.begin_with(begin).await;
    if let Some(metrics) = metrics {
        let micros = started.elapsed().as_micros().try_into().unwrap_or(u64::MAX);
        metrics.pool_begin_micros.fetch_add(micros, Ordering::Relaxed);
        metrics.pool_begin_max_micros.fetch_max(micros, Ordering::Relaxed);
        metrics.pool_begin_count.fetch_add(1, Ordering::Relaxed);
    }
    let mut tx = result?;
    sqlx::query!("SET LOCAL TIME ZONE 'UTC'")
        .execute(&mut *tx)
        .await?;
    sqlx::query!("SET LOCAL DateStyle = 'ISO, YMD'")
        .execute(&mut *tx)
        .await?;
    sqlx::query!("SET LOCAL lock_timeout = '500ms'")
        .execute(&mut *tx)
        .await?;
    sqlx::query!("SET LOCAL statement_timeout = '5s'")
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub(crate) async fn begin_exclusive(
    pool: &PgPool,
) -> Result<Transaction<'static, Postgres>, Error> {
    let mut tx = begin_bounded(pool, false, None).await?;
    sqlx::query!("SELECT pg_advisory_xact_lock($1)", ADMISSION_LOCK)
        .execute(&mut *tx)
        .await?;
    Ok(tx)
}

pub(crate) async fn check_identity(
    db: &mut PgConnection,
    expected: Identity,
    lane: Option<Lane>,
) -> Result<Installation, Error> {
    let row = sqlx::query!(
        r#"SELECT server_id, incarnation, authority_epoch::bigint AS "authority_epoch!",
                  admission_mode, pg_is_in_recovery() AS "replica!",
                  (current_setting('transaction_read_only') = 'on') AS "read_only!",
                  EXISTS (SELECT FROM checklist.promotion_boundary WHERE promoted_at IS NULL)
                    AS "unpromoted!",
                  EXISTS (SELECT FROM checklist.events_default) AS "events_misplaced!"
           FROM checklist.installation"#
    )
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::ContinuityUnproved)?;
    if row.server_id != expected.server_id || row.incarnation != expected.incarnation || row.replica
    {
        return Err(Error::ContinuityUnproved);
    }
    let writable = row.admission_mode == "writable" && !row.unpromoted && !row.read_only;
    let allowed = match lane {
        None => true,
        Some(Lane::Read | Lane::Snapshot) => {
            matches!(row.admission_mode.as_str(), "writable" | "read_only")
        }
        Some(Lane::Write) => writable,
    };
    if !allowed || (lane.is_some() && row.events_misplaced) {
        return Err(Error::Fenced);
    }
    Ok(Installation {
        authority_epoch: row.authority_epoch,
        writable,
    })
}

/// Take after the domain locks and before the first insert that uses
/// record_storage_order. Hold through allocation and commit.
pub async fn lock_record_order(db: &mut PgConnection) -> Result<(), Error> {
    const RECORD_ORDER_LOCK: i64 = 0x434c_5245_434f_5244;
    sqlx::query!("SELECT pg_advisory_xact_lock($1)", RECORD_ORDER_LOCK)
        .execute(db)
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
