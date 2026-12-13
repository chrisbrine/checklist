#[cfg(feature = "difftest-fixture")]
use crate::reconcile_operations;
use crate::{AdmissionStore, reconcile_selected};
use checklist_store_core::{Error, Lane};
use sqlx::PgConnection;
use std::time::Duration;

/// A client may replay the same command for this long after its driver's lease
/// or deferral ends; the replay resumes the operation in place.
const REPORT_RECLAIM_GRACE: Duration = Duration::from_secs(60);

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
        reclaim_reports(&mut tx, Duration::ZERO).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Settle report operations whose request driver stopped. Each one fails as
    /// OPERATION_INTERRUPTED; a same-command replay readmits it.
    pub async fn reclaim_report_operations(&self) -> Result<u64, Error> {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let settled = reclaim_reports(&mut tx, REPORT_RECLAIM_GRACE).await?;
        tx.commit().await?;
        Ok(settled)
    }
}

async fn reclaim_reports(db: &mut PgConnection, grace: Duration) -> Result<u64, Error> {
    crate::repair_semantic_commits(db, None).await?;
    let settled = sqlx::query(include_str!("reclaim_orphaned_reports.sql"))
        .bind(grace.as_secs_f64())
        .execute(db)
        .await?;
    Ok(settled.rows_affected())
}
