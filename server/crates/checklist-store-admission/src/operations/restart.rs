#[cfg(feature = "difftest-fixture")]
use crate::reconcile_operations;
use crate::{AdmissionStore, reconcile_selected};
use checklist_store_core::{Error, Lane};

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
        tx.commit().await?;
        Ok(())
    }
}
