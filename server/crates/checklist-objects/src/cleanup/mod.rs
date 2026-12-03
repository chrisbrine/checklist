//! Frozen clear schedules and exact, durable Trash effects.

pub(crate) mod schedule;
pub(crate) mod trash;

pub use schedule::{
    Apply, ClearSchedules, Filter, Page, ScheduledObject, Summary, apply, automatic,
    automatic_candidate, result_page, retire_expired,
};
pub use trash::{Cleanup, ExactItem, RecheckExact, Step, Sweep, WorkerPermit};

use crate::backend;
use sqlx::{
    Either, PgConnection, PgPool, Postgres,
    pool::PoolConnection,
    postgres::{PgAdvisoryLock, PgAdvisoryLockGuard},
};
use uuid::Uuid;

#[derive(Debug)]
pub enum Error {
    Changed,
    Forbidden,
    Missing,
    CursorReset,
    ScheduleLimit,
    BackupRequired,
    CaptureBlocked,
    Busy,
    Unproved,
    Database(sqlx::Error),
    Storage(backend::Error),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Changed => "REVISION_CONFLICT",
            Self::Forbidden => "FORBIDDEN",
            Self::Missing => "NOT_FOUND",
            Self::CursorReset => "CURSOR_RESET",
            Self::ScheduleLimit => "CLEAR_SCHEDULE_LIMIT",
            Self::BackupRequired => "BACKUP_PROOF_REQUIRED",
            Self::CaptureBlocked => "BACKUP_CAPTURE_ACTIVE",
            Self::Busy => "OBJECT_RETENTION_BUSY",
            Self::Unproved => "OBJECT_EFFECT_UNPROVED",
            Self::Database(_) | Self::Storage(_) => "OBJECT_STORE_UNAVAILABLE",
        }
    }
}

impl From<sqlx::Error> for Error {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

impl From<backend::Error> for Error {
    fn from(error: backend::Error) -> Self {
        Self::Storage(error)
    }
}

pub(crate) async fn primary(db: &mut PgConnection, incarnation: Uuid) -> Result<(), Error> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(4849322660381414401)")
        .execute(&mut *db)
        .await?;
    let same: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.installation
                       WHERE singleton AND incarnation=$1 AND admission_mode='writable'
                         AND NOT pg_is_in_recovery()
                         AND NOT EXISTS(SELECT FROM checklist.promotion_boundary
                                        WHERE promoted_at IS NULL))",
    )
    .bind(incarnation)
    .fetch_one(db)
    .await?;
    if same { Ok(()) } else { Err(Error::Forbidden) }
}

pub(crate) async fn lock(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT checklist.lock_object_retention()")
        .execute(db)
        .await?;
    Ok(())
}

/// Serialize attempts for one exact effect across transactions and byte I/O.
/// Let acquisition finish if its caller is cancelled so the SQLx guard can
/// release a lock obtained in flight before the pool reuses the connection.
pub(crate) async fn exclusive_effect(
    primary: &PgPool,
    id: Uuid,
) -> Result<PgAdvisoryLockGuard<PoolConnection<Postgres>>, Error> {
    let primary = primary.clone();
    tokio::spawn(async move {
        let lock = PgAdvisoryLock::new(format!("checklist.retention.effect:{id}"));
        match lock.try_acquire(primary.acquire().await?).await? {
            Either::Left(guard) => Ok(guard),
            Either::Right(_) => Err(Error::Busy),
        }
    })
    .await
    .map_err(|_| Error::Unproved)?
}

pub(crate) async fn capture_active(db: &mut PgConnection) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.backup_capture_barriers WHERE state='draining')",
    )
    .fetch_one(db)
    .await?)
}
