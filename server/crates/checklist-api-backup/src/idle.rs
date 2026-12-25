use super::lanes::{BYTES_JOB, BackupLanes};
use super::{BackupWorker, Duration, Error, StorageError, Store};

const PRESEAL_BATCH: i64 = 64;
const IDLE_PRESEAL_INTERVAL: Duration = Duration::from_secs(15);

impl BackupWorker {
    pub(super) async fn idle_turn(
        &mut self,
        store: &Store,
        due: BackupLanes,
    ) -> Result<bool, Error> {
        if due.retention && self.automatic_retention(store).await? {
            return Ok(true);
        }
        let clear = checklist_api_objects::object_retention::CLEAR_JOB;
        let scheduled = self.lane_cleanup(store, due.clear, clear).await;
        let exact = self.lane_cleanup(store, due.bytes, BYTES_JOB).await;
        if scheduled? || exact? {
            return Ok(true);
        }
        Ok(self.preseal_turn().await.unwrap_or_else(|error| {
            eprintln!("private object preseal deferred [{}]", error.code());
            false
        }))
    }

    async fn lane_cleanup(&self, store: &Store, due: bool, kind: &str) -> Result<bool, Error> {
        match due {
            true => self.cleanup_turn(store, kind).await,
            false => Ok(false),
        }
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
