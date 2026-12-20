#[cfg(feature = "difftest-fixture")]
use crate::reconcile_operations;
use crate::{AdmissionStore, reconcile_selected};
use checklist_store_core::{Error, Lane};
use sqlx::{PgConnection, PgExecutor, PgPool, Postgres, Transaction};
use std::time::Duration;
use tokio::time::{Instant, MissedTickBehavior, interval_at};
use uuid::Uuid;

/// A client may replay a report or batch verdict for this long after its driver's
/// lease or deferral ends; the replay resumes the operation in place.
const LEASED_RECLAIM_GRACE: Duration = Duration::from_secs(60);
/// An upload commit drive has no lease. A live drive renews its stamp every
/// UPLOAD_DRIVE_RENEWAL, so a drive stamped this long ago has stopped (CL-784).
const UPLOAD_DRIVE_GRACE: Duration = Duration::from_secs(300);
/// Renew a live drive's stamp this often while Garage copies or reads back its bytes. A
/// 700 MiB archive read twice under host I/O pressure can take longer than the grace.
pub const UPLOAD_DRIVE_RENEWAL: Duration = Duration::from_secs(60);

impl AdmissionStore {
    /// Use during startup after draining/fencing the previous worker runtime.
    #[cfg(feature = "difftest-fixture")]
    pub async fn restart_operations(&self) -> Result<(), Error> {
        let (mut tx, _) = self.primary.begin_maintenance(Some(Lane::Write)).await?;
        reconcile_operations(&mut tx, "OPERATION_INTERRUPTED").await?;
        tx.commit().await?;
        Ok(())
    }

    /// Reconcile only the runtime lanes whose previous writer has stopped.
    pub async fn restart_http_operations(&self) -> Result<(), Error> {
        let (mut tx, _) = self.primary.begin_maintenance(Some(Lane::Write)).await?;
        reconcile_selected(
            &mut tx,
            "OPERATION_INTERRUPTED",
            &[
                "backup_create",
                "backup_export",
                "backup_prune",
                "backup_prune_preview",
                "backup_incomplete_preview",
                "backup_incomplete_retire",
                "restore_create",
                "restore_preview",
                "media_round_delete",
                "review_evidence_add",
                "batch_review_record",
                "t3_thread_start",
            ],
        )
        .await?;
        sqlx::query(include_str!("interrupt_unstarted_reports.sql"))
            .execute(&mut *tx)
            .await?;
        // The previous HTTP drivers have stopped, so every ended lease is orphaned.
        reclaim_requests(&mut tx, Duration::ZERO, Duration::ZERO).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Settle operations that only a request drives (reports, batch verdicts and
    /// upload commits) once that driver stopped. Each one fails as
    /// OPERATION_INTERRUPTED; a same-command replay readmits it.
    pub async fn reclaim_request_operations(&self) -> Result<u64, Error> {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let settled = reclaim_requests(&mut tx, LEASED_RECLAIM_GRACE, UPLOAD_DRIVE_GRACE).await?;
        tx.commit().await?;
        Ok(settled)
    }
}

/// Commit the transaction that starts an upload commit drive, stamping that start
/// on its unleased job. Reclaim treats a drive older than UPLOAD_DRIVE_GRACE as stopped.
pub async fn commit_upload_drive(
    mut db: Transaction<'_, Postgres>,
    operation: Uuid,
) -> Result<(), Error> {
    stamp_upload_drive(&mut *db, operation).await?;
    db.commit().await?;
    Ok(())
}

/// Run the storage work of a started upload commit drive and renew its stamp every
/// `every` until the work ends (CL-784). Reclaim then settles only a drive that stopped:
/// a dropped request drops this renewal with its work. A failed renewal waits a tick.
pub async fn renew_upload_drive<T>(
    pool: &PgPool,
    operation: Uuid,
    every: Duration,
    work: impl Future<Output = T>,
) -> T {
    let mut work = std::pin::pin!(work);
    let mut ticks = interval_at(Instant::now() + every, every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _output = &mut work => return _output,
            _tick = ticks.tick() => {
                let _renewed = stamp_upload_drive(pool, operation).await;
            }
        }
    }
}

async fn stamp_upload_drive(db: impl PgExecutor<'_>, operation: Uuid) -> Result<(), Error> {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at = clock_timestamp()
         WHERE kind = 'operation' AND dedupe_key = $1 AND target_id = $1 AND state = 'ready'",
    )
    .bind(operation.to_string())
    .execute(db)
    .await?;
    Ok(())
}

async fn reclaim_requests(
    db: &mut PgConnection,
    leased: Duration,
    upload: Duration,
) -> Result<u64, Error> {
    crate::repair_semantic_commits(db, None).await?;
    let settled = sqlx::query(include_str!("reclaim_orphaned_requests.sql"))
        .bind(leased.as_secs_f64())
        .bind(upload.as_secs_f64())
        .execute(db)
        .await?;
    Ok(settled.rows_affected())
}
