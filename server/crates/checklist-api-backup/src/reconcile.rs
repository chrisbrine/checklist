//! Reconcile exhausted and terminally failed backup captures whose barrier stayed open.

use super::{BackupWorker, Error, StorageError, Store, Uuid, retire_generation_scratch};

impl BackupWorker {
    pub(super) async fn reconcile_captures(&self, store: &Store) -> Result<bool, Error> {
        if self.reconcile_exhausted_capture(store).await? {
            return Ok(true);
        }
        self.reconcile_abandoned_capture(store).await
    }

    async fn reconcile_exhausted_capture(&self, store: &Store) -> Result<bool, Error> {
        let Some(id) = store.next_exhausted_backup_create().await? else {
            return Ok(false);
        };
        self.abort_capture_barrier(id).await?;
        if let Err(error) = retire_generation_scratch(&self.scratch, id).await {
            eprintln!("private exhausted capture scratch deferred [{error:?}]");
        }
        let finished = store.finish_exhausted_backup_create(id).await?;
        if finished {
            store.rearm_backup_waiters().await?;
        }
        Ok(finished)
    }

    async fn reconcile_abandoned_capture(&self, store: &Store) -> Result<bool, Error> {
        let Some(id) = store.next_abandoned_backup_capture().await? else {
            return Ok(false);
        };
        self.abort_capture_barrier(id).await?;
        if let Err(error) = retire_generation_scratch(&self.scratch, id).await {
            eprintln!("private abandoned capture scratch deferred [{error:?}]");
        }
        store.rearm_backup_waiters().await?;
        Ok(true)
    }

    pub(super) async fn abort_capture_barrier(&self, id: Uuid) -> Result<(), Error> {
        match self.captures.abort(id).await {
            Ok(()) | Err(StorageError::Changed) => Ok(()),
            Err(_) => Err(Error::EffectRequiresReconciliation),
        }
    }
}
