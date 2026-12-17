use super::{CaptureEffect, Captures, FileProof, Res, spool::*, unproved};
use checklist_object_delta::incremental::{
    CaptureMetadata, MANIFEST_BUFFER_BYTES, SealCounts, SealSummary,
};
pub(super) use checklist_object_delta::incremental::{
    SnapshotManifestHeader as ManifestHeader, SnapshotManifestObject as ManifestObject,
    SnapshotManifestWriter as ManifestWriter, expect_manifest_line as expect_line,
    read_manifest_line as read_line, verify_snapshot_manifest as verify_manifest_file,
};
use checklist_object_operations::backups::evict_page_cache;
use sqlx::PgConnection;
use std::path::{Path, PathBuf};
use tokio::{io::BufReader, time::Instant};
use uuid::Uuid;

impl Captures {
    /// Continuously pre-seal newly available managed objects into the
    /// content-addressed sealed store outside any capture barrier.
    pub async fn preseal_batch(&self, limit: i64) -> Res<SealCounts> {
        let Ok(mut local) = self.materializing.try_lock() else {
            return Ok(SealCounts::default());
        };
        local
            .preseal_batch(
                &self.primary,
                self.incarnation,
                &self.managed,
                &self.recovery,
                limit,
            )
            .await
    }

    /// Keep the orphan sweep running between idle candidate probes.
    pub async fn sweep_presealed_orphans(&self, limit: i64) -> Res<()> {
        let Ok(mut local) = self.materializing.try_lock() else {
            return Ok(());
        };
        local
            .sweep_orphans(&self.primary, self.incarnation, &self.recovery, limit)
            .await
    }

    pub(super) async fn write_manifest(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        path: &Path,
        metadata: &CaptureMetadata,
        effect: &CaptureEffect,
    ) -> Res<((PathBuf, FileProof, [u8; 32]), SealSummary, (u64, u64))> {
        let header = ManifestHeader::from_metadata(operation, metadata);
        retire_spool(path).await?;
        let staged = attempt_path(path, operation)?;
        let mut encrypted = create_private(&staged).await?;
        let mut manifest = ManifestWriter::new(self.recovery.spool_writer(&mut encrypted).await?);
        manifest.write_line(&header).await?;
        let t_seal = Instant::now();
        let summary = self
            .seal_and_stream_manifest(db, operation, metadata, &mut manifest, effect)
            .await?;
        let seal_ms = t_seal.elapsed().as_millis() as u64;
        let t_ver = Instant::now();
        manifest.shutdown().await?;
        encrypted.sync_all().await.map_err(unproved)?;
        evict_page_cache(&encrypted);
        drop(encrypted);
        let reader = self
            .recovery
            .spool_reader(open_private(&staged).await?)
            .await?;
        let r = BufReader::with_capacity(MANIFEST_BUFFER_BYTES, reader);
        let (proof, inv_digest) =
            verify_manifest_file(db, r, &header, metadata.parent_proof_order).await?;
        let verify_ms = t_ver.elapsed().as_millis() as u64;
        Ok(((staged, proof, inv_digest), summary, (seal_ms, verify_ms)))
    }
}
