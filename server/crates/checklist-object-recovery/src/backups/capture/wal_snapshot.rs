use super::{
    Captures, FileProof, MAX_CAPTURE_OBJECTS, Res, StoredObject, primary,
    snapshot::{commit_capturing, lock_and_clear_draining},
    spool::*,
    unproved,
};
use checklist_object_delta::incremental::{
    CaptureMetadata, DeltaFreeze, WalPin, WalSnapshotConfig, finish_wal_seal, freeze_incremental,
    pin_consistent_wal_snapshot,
};
use checklist_object_operations::backups::evict_page_cache;
use sqlx::{Connection, PgConnection};
use std::path::Path;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

impl Captures {
    pub(super) async fn freeze_wal(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        path: &Path,
        cfg: &WalSnapshotConfig,
    ) -> Res<()> {
        let id = operation.to_string();
        let (freeze, pin) = self.pin_and_freeze(db, operation, &id, cfg).await?;
        retire_spool(path).await?;
        let database_part = Uuid::new_v4();
        let point = finish_wal_seal(db, operation, self.incarnation, cfg, pin).await?;
        let bytes = serde_json::to_vec(&point.checkpoint).map_err(unproved)?;
        let proof = self.write_checkpoint(path, database_part, &bytes).await?;
        let locator = self
            .recovery
            .locator(&format!("system/backups/{operation}/database/{database_part}"))?;
        let wal = (
            "wal_lsn",
            Some(point.checkpoint.base_backup),
            Some(point.checkpoint.end_lsn),
            point.wal_seal_ms,
        );
        let metadata = CaptureMetadata::from_freeze(
            self.incarnation,
            point.checkpoint.event_head,
            freeze,
            StoredObject { locator, proof },
            wal,
        );
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        commit_capturing(&mut tx, &id, database_part, &metadata).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn pin_and_freeze(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        id: &str,
        cfg: &WalSnapshotConfig,
    ) -> Res<(DeltaFreeze, WalPin)> {
        let (mut tx, pin) =
            pin_consistent_wal_snapshot(&self.primary, db, operation, self.incarnation, cfg)
                .await?;
        lock_and_clear_draining(&mut tx, id).await?;
        let freeze =
            freeze_incremental(&mut tx, id, self.managed.bucket(), MAX_CAPTURE_OBJECTS).await?;
        tx.commit().await?;
        Ok((freeze, pin))
    }

    async fn write_checkpoint(&self, path: &Path, part: Uuid, bytes: &[u8]) -> Res<FileProof> {
        let staged = attempt_path(path, part)?;
        let mut encrypted = create_private(&staged).await?;
        let mut writer = self.recovery.spool_writer(&mut encrypted).await?;
        writer.write_all(bytes).await.map_err(unproved)?;
        writer.shutdown().await.map_err(unproved)?;
        drop(writer);
        encrypted.sync_all().await.map_err(unproved)?;
        evict_page_cache(&encrypted);
        drop(encrypted);
        sync_parent(&staged).await?;
        Ok(FileProof::of(bytes))
    }
}
