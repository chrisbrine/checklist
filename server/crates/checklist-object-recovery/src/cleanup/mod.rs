//! Frozen clear schedules and exact, durable Trash effects.

pub(crate) mod schedule;
pub(crate) mod trash;
mod upload_quota;

pub use schedule::{
    Apply, ClearSchedules, Filter, Page, ScheduledObject, Summary, apply, automatic,
    automatic_candidate, result_page, retire_expired,
};
pub use trash::{Cleanup, ExactItem, RecheckExact, Step, Sweep, WorkerPermit};
pub use upload_quota::reclaim_upload_quota;

pub use checklist_object_operations::StorageError as Error;
use sqlx::{
    Either, PgConnection, PgPool, Postgres,
    pool::PoolConnection,
    postgres::{PgAdvisoryLock, PgAdvisoryLockGuard},
};
use uuid::Uuid;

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
