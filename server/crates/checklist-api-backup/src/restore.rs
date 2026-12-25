use super::*;
use checklist_object_operations::StorageError as RecoveryError;
use checklist_object_recovery::backups::{StagedRecovery, WalCheckpoint};
use serde_json::{Value, json};

enum RestoreError {
    Changed,
    TargetUnavailable,
    VerificationFailed,
    WalHostRestoreRequired(Value),
}

impl From<RecoveryError> for RestoreError {
    fn from(error: RecoveryError) -> Self {
        match error {
            RecoveryError::Changed => Self::Changed,
            _ => Self::VerificationFailed,
        }
    }
}

impl BackupWorker {
    pub(super) async fn restore(
        &self,
        store: &Store,
        operation: &mut PrivateOperation<'_>,
    ) -> Result<(), Error> {
        let selected = match operation.begin_restore().await? {
            Ok(selected) => selected,
            Err(refusal) => return operation.finish_restore(Err(refusal)).await,
        };
        let RestoreSource::BackupId(backup) = &selected.source else {
            return Err(Error::Conflict);
        };
        let generation = Uuid::parse_str(backup).map_err(|_| Error::Conflict)?;
        let id = operation.id();
        let directory = self.scratch.join(id.to_string());
        let keep = operation.method() == "restore_create";
        if !matches!(tokio::fs::symlink_metadata(&directory).await, Err(error) if error.kind() == std::io::ErrorKind::NotFound)
        {
            return operation
                .finish_restore(Err(restore_failure("RESTORE_TARGET_UNAVAILABLE")))
                .await;
        }
        let target = RestoreTarget {
            id,
            generation,
            directory,
            keep,
        };
        let restore = tokio::time::timeout(
            CAPTURE_TIMEOUT,
            self.restore_selected(store, selected, &target),
        );
        let result =
            map_restore_outcome(renew_during(restore, async || operation.renew().await).await?);
        if (!keep || result.is_err()) && remove_staging_dir(&target.directory).await.is_err() {
            return operation
                .finish_restore(Err(restore_failure("RESTORE_CLEANUP_FAILED")))
                .await;
        }
        operation.finish_restore(result).await
    }

    async fn restore_selected(
        &self,
        store: &Store,
        selected: checklist_store_backup_records::restore::RestoreSelection,
        target: &RestoreTarget,
    ) -> Result<VerifiedRestore, RestoreError> {
        let staged = self
            .captures
            .stage_recovery(target.id, target.generation, &target.directory)
            .await?;
        let manifest = Digest::from_slice(&staged.manifest_sha256())
            .map_err(|_| RestoreError::VerificationFailed)?;
        if selected
            .expected_manifest
            .is_some_and(|expected| expected != manifest)
        {
            return Err(RestoreError::Changed);
        }
        if let Some(cp) = staged.wal_checkpoint() {
            return Err(RestoreError::WalHostRestoreRequired(wal_host_restore_body(
                &staged, manifest, cp,
            )));
        }
        let pg = PgRestore::load(&self.scratch, &self.dump.program, &self.dump.service_file)
            .map_err(|_| RestoreError::TargetUnavailable)?;
        let server = store.identity().server_id;
        let result = pg
            .restore(
                target.id,
                &target.directory.join("database.pg"),
                target.keep,
                async |db| {
                    verify_isolated_restore(
                        db,
                        &staged,
                        &target.directory,
                        server,
                        target.keep.then_some(target.id),
                    )
                    .await
                    .map_err(|_| RecoveryError::Unproved)
                },
            )
            .await?;
        Ok(VerifiedRestore {
            source: selected.source,
            manifest_sha256: manifest,
            result,
        })
    }
}

fn map_restore_outcome(
    outcome: Result<Result<VerifiedRestore, RestoreError>, tokio::time::error::Elapsed>,
) -> Result<VerifiedRestore, Terminal> {
    match outcome {
        Ok(Ok(verified)) => Ok(verified),
        Ok(Err(RestoreError::Changed)) => Err(restore_failure("RESTORE_PREVIEW_CHANGED")),
        Ok(Err(RestoreError::TargetUnavailable)) => {
            Err(restore_failure("RESTORE_TARGET_UNAVAILABLE"))
        }
        Ok(Err(RestoreError::WalHostRestoreRequired(body))) => Err(Terminal::Failure {
            code: "WAL_CHECKPOINT_HOST_RESTORE_REQUIRED".into(),
            body: Some(ReceiptBody::Inline(body)),
        }),
        Ok(Err(RestoreError::VerificationFailed)) | Err(_) => {
            Err(restore_failure("RESTORE_VERIFICATION_FAILED"))
        }
    }
}

fn wal_host_restore_body(staged: &StagedRecovery, manifest: Digest, cp: &WalCheckpoint) -> Value {
    json!({
        "backup_id": staged.generation().to_string(),
        "manifest_sha256": manifest,
        "database_kind": "wal_lsn",
        "verified": true,
        "host_restore_required": true,
        "base_backup": cp.base_backup,
        "end_lsn": cp.end_lsn,
        "restore_point": cp.restore_point,
        "timeline": cp.timeline,
        "event_head": cp.event_head,
        "authority_epoch": cp.authority_epoch,
        "ledger_sha256": cp.ledger_sha256,
        "wal_segment": cp.wal_segment,
        "managed_files": staged.object_count(),
        "managed_bytes": staged.logical_bytes(),
    })
}

async fn remove_staging_dir(directory: &std::path::Path) -> std::io::Result<()> {
    match tokio::fs::remove_dir_all(directory).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

struct RestoreTarget {
    id: Uuid,
    generation: Uuid,
    directory: PathBuf,
    keep: bool,
}
