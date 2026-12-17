use super::{BackupWorker, Duration, Error, StorageError, Store};

const PRESEAL_BATCH: i64 = 64;
const IDLE_PRESEAL_INTERVAL: Duration = Duration::from_secs(15);

impl BackupWorker {
    pub(super) async fn idle_turn(&mut self, store: &Store) -> Result<bool, Error> {
        if self.automatic_retention(store).await? {
            return Ok(true);
        }
        let scheduled = self
            .cleanup_turn(store, checklist_api::object_retention::CLEAR_JOB)
            .await;
        let exact = self.cleanup_turn(store, "retention_bytes").await;
        if scheduled? || exact? {
            return Ok(true);
        }
        Ok(self.preseal_turn().await.unwrap_or_else(|error| {
            eprintln!("private object preseal deferred [{}]", error.code());
            false
        }))
    }

    async fn preseal_turn(&mut self) -> Result<bool, StorageError> {
        if tokio::time::Instant::now() < self.next_preseal {
            self.captures.sweep_presealed_orphans(PRESEAL_BATCH).await?;
            return Ok(false);
        }
        let counts = self.captures.preseal_batch(PRESEAL_BATCH).await?;
        let active = counts.encrypted + counts.reflinked + counts.copied + counts.reused > 0;
        if !active {
            self.next_preseal = tokio::time::Instant::now() + IDLE_PRESEAL_INTERVAL;
        }
        Ok(active)
    }
}
