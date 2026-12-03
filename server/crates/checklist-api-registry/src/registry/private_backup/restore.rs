use super::*;
use checklist_object_operations::StorageError as RecoveryError;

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
        let pg = match PgRestore::load(&self.scratch, &self.dump.program, &self.dump.service_file) {
            Ok(pg) => pg,
            Err(_) => {
                return operation
                    .finish_restore(Err(restore_failure("RESTORE_TARGET_UNAVAILABLE")))
                    .await;
            }
        };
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
            pg,
        };
        let restore = tokio::time::timeout(
            CAPTURE_TIMEOUT,
            self.restore_selected(store, selected, &target),
        );
        let result = renew_during(restore, async || operation.renew().await).await?;
        let result = match result {
            Ok(Ok(verified)) => Ok(verified),
            Ok(Err(RecoveryError::Changed)) => Err(restore_failure("RESTORE_PREVIEW_CHANGED")),
            Ok(Err(_)) | Err(_) => Err(restore_failure("RESTORE_VERIFICATION_FAILED")),
        };
        if !keep || result.is_err() {
            match tokio::fs::remove_dir_all(&target.directory).await {
                Ok(()) => (),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
                Err(_) => {
                    return operation
                        .finish_restore(Err(restore_failure("RESTORE_CLEANUP_FAILED")))
                        .await;
                }
            }
        }
        operation.finish_restore(result).await
    }
    async fn restore_selected(
        &self,
        store: &Store,
        selected: checklist_store_records::backup_records::restore::RestoreSelection,
        target: &RestoreTarget,
    ) -> Result<VerifiedRestore, RecoveryError> {
        let RestoreTarget {
            id,
            generation,
            directory,
            keep,
            pg,
        } = target;
        let (id, generation, keep) = (*id, *generation, *keep);
        let staged = self
            .captures
            .stage_recovery(id, generation, directory)
            .await?;
        let manifest =
            Digest::from_slice(&staged.manifest_sha256()).map_err(|_| RecoveryError::Unproved)?;
        if selected
            .expected_manifest
            .is_some_and(|expected| expected != manifest)
        {
            return Err(RecoveryError::Changed);
        }
        let server = store.identity().server_id;
        let result = pg
            .restore(id, &directory.join("database.pg"), keep, async |db| {
                verify_isolated_restore(db, &staged, directory, server, keep.then_some(id))
                    .await
                    .map_err(|_| RecoveryError::Unproved)
            })
            .await?;
        Ok(VerifiedRestore {
            source: selected.source,
            manifest_sha256: manifest,
            result,
        })
    }
}

struct RestoreTarget {
    id: Uuid,
    generation: Uuid,
    directory: PathBuf,
    keep: bool,
    pg: PgRestore,
}
