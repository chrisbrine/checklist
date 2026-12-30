use super::super::FileProof;
use super::{
    CAPTURE_TIMEOUT, Captures, Error, Locator, Res, StoredObject,
    manifest::{ManifestHeader, ManifestObject, expect_line, read_line},
    primary,
    spool::{create_private, file_reader, sync_parent},
    unproved,
};
use checklist_object_delta::incremental::{WalCheckpoint, parse_and_verify_wal_checkpoint};
use sqlx::PgConnection;
use std::path::Path;
use tokio::io::AsyncBufReadExt;
use uuid::Uuid;

const VERIFY_INVENTORY_PAGE: i64 = 1024;
type InventoryEntry = (Uuid, String, String, i64, Vec<u8>);

/// Private materialized recovery. It exposes only the operator's staged files.
/// 7Ab imports these into a separate, fenced database and managed bucket.
pub struct StagedRecovery {
    generation: Uuid,
    incarnation: Uuid,
    manifest_sha256: [u8; 32],
    event_head: i64,
    object_count: i64,
    logical_bytes: i64,
    database_proof: FileProof,
    captured_at: time::OffsetDateTime,
    wal_checkpoint: Option<WalCheckpoint>,
}
impl StagedRecovery {
    pub fn generation(&self) -> Uuid {
        self.generation
    }
    pub fn incarnation(&self) -> Uuid {
        self.incarnation
    }
    pub fn manifest_sha256(&self) -> [u8; 32] {
        self.manifest_sha256
    }
    pub fn event_head(&self) -> i64 {
        self.event_head
    }
    pub fn object_count(&self) -> i64 {
        self.object_count
    }
    pub fn logical_bytes(&self) -> i64 {
        self.logical_bytes
    }
    pub fn database_proof(&self) -> FileProof {
        self.database_proof
    }
    pub fn captured_at(&self) -> time::OffsetDateTime {
        self.captured_at
    }
    pub fn wal_checkpoint(&self) -> Option<&WalCheckpoint> {
        self.wal_checkpoint.as_ref()
    }
    /// Match the restored inventory to the authenticated manifest in order.
    /// Keyset-page through `objects_pkey` so verification needs no full-table sort.
    pub async fn verify_inventory(&self, db: &mut PgConnection, directory: &Path) -> Res<()> {
        let mut manifest = file_reader(&directory.join("manifest.ndjson")).await?;
        let mut line = Vec::with_capacity(512);
        expect_line(&mut manifest, &mut line).await?;
        let (mut verified, mut after) = (0_i64, None);
        while let Some(page) = next_inventory_page(&mut *db, after).await? {
            after = self
                .verify_inventory_batch(&mut manifest, &mut line, &page, &mut verified)
                .await?;
        }
        if verified != self.object_count || read_line(&mut manifest, &mut line).await? {
            return Err(Error::Unproved);
        }
        Ok(())
    }
    async fn verify_inventory_batch(
        &self,
        manifest: &mut (impl AsyncBufReadExt + Unpin),
        line: &mut Vec<u8>,
        page: &[InventoryEntry],
        verified: &mut i64,
    ) -> Res<Option<Uuid>> {
        let mut last = None;
        for (id, bucket, key, size, digest) in page {
            (*verified < self.object_count)
                .then_some(())
                .ok_or(Error::Unproved)?;
            expect_line(manifest, line).await?;
            let item: ManifestObject = serde_json::from_slice(line).map_err(unproved)?;
            let ok = *id == item.id
                && bucket == item.source.bucket()
                && key == item.source.key()
                && u64::try_from(*size).ok() == Some(item.backup.proof.bytes)
                && digest.as_slice() == item.backup.proof.sha256;
            ok.then_some(()).ok_or(Error::Unproved)?;
            *verified += 1;
            last = Some(*id);
        }
        Ok(last)
    }
}
async fn next_inventory_page(
    db: &mut PgConnection,
    after: Option<Uuid>,
) -> Res<Option<Vec<InventoryEntry>>> {
    let sql = if after.is_some() {
        include_str!("verify_inventory_next.sql")
    } else {
        include_str!("verify_inventory_first.sql")
    };
    let mut query = sqlx::query_as(sql);
    if let Some(after) = after {
        query = query.bind(after);
    }
    let page = query.bind(VERIFY_INVENTORY_PAGE).fetch_all(db).await?;
    Ok((!page.is_empty()).then_some(page))
}
impl Captures {
    /// Requires the exact active 3Hb managed restore hold. A private,
    /// exclusively owned directory receives byte-verified files by opaque ID.
    /// The path never enters a receipt, event, or portable projection.
    pub async fn stage_recovery(
        &self,
        operation: Uuid,
        generation: Uuid,
        output: &Path,
    ) -> Res<StagedRecovery> {
        tokio::time::timeout(
            CAPTURE_TIMEOUT,
            self.stage_recovery_inner(operation, generation, output),
        )
        .await
        .map_err(unproved)?
    }
    async fn stage_recovery_inner(
        &self,
        operation: Uuid,
        generation: Uuid,
        output: &Path,
    ) -> Res<StagedRecovery> {
        let (manifest, captured_at) = self.restore_manifest(operation, generation).await?;
        let mut builder = tokio::fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(output).await.map_err(unproved)?;
        let path = output.join("manifest.ndjson");
        self.stage_file(&manifest, &path).await?;
        let (mut input, mut line) = (file_reader(&path).await?, Vec::with_capacity(512));
        expect_line(&mut input, &mut line).await?;
        let header = ManifestHeader::parse(&line, generation, super::MAX_CAPTURE_OBJECTS)?;
        let db_path = output.join("database.pg");
        self.stage_file(&header.database, &db_path).await?;
        let wal_checkpoint = self.load_wal_checkpoint(&header, &db_path).await?;
        self.stage_managed_files(&mut input, &header, output)
            .await?;
        sync_parent(&path).await?;
        sync_parent(output).await?;
        Ok(StagedRecovery {
            generation,
            incarnation: header.incarnation,
            manifest_sha256: manifest.proof.sha256,
            event_head: header.event_head,
            object_count: header.objects,
            logical_bytes: header.logical_bytes,
            database_proof: header.database.proof,
            captured_at,
            wal_checkpoint,
        })
    }
    async fn load_wal_checkpoint(
        &self,
        header: &ManifestHeader,
        db_path: &Path,
    ) -> Res<Option<WalCheckpoint>> {
        match header.database_kind.as_deref() {
            None | Some("logical_pg_dump") => Ok(None),
            Some("wal_lsn") => {
                let bytes = tokio::fs::read(db_path).await.map_err(unproved)?;
                let dir = self.wal_config.as_ref().map(|c| c.state_dir.as_path());
                Ok(Some(
                    parse_and_verify_wal_checkpoint(&bytes, header, dir).await?,
                ))
            }
            Some(_) => Err(Error::Unproved),
        }
    }
    async fn restore_manifest(
        &self,
        operation: Uuid,
        generation: Uuid,
    ) -> Res<(StoredObject, time::OffsetDateTime)> {
        let mut tx = self.primary.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (bucket, key, size, digest, captured_at): (
            String,
            String,
            i64,
            Vec<u8>,
            time::OffsetDateTime,
        ) = sqlx::query_as(include_str!("restore_manifest.sql"))
            .bind(generation.to_string())
            .bind(operation)
            .bind(self.incarnation)
            .fetch_optional(&mut *tx)
            .await?
            .ok_or(Error::Forbidden)?;
        tx.commit().await?;
        let locator = Locator::new(&bucket, &key)?;
        if !key.starts_with(&format!("system/backups/{generation}/manifest/")) {
            return Err(Error::Unproved);
        }
        let proof = FileProof {
            bytes: size.try_into().map_err(unproved)?,
            sha256: digest.try_into().map_err(unproved)?,
        };
        Ok((StoredObject { locator, proof }, captured_at))
    }
    async fn stage_managed_files(
        &self,
        input: &mut (impl AsyncBufReadExt + Unpin),
        header: &ManifestHeader,
        output: &Path,
    ) -> Res<()> {
        let (mut previous, mut total, mut line) = (None, 0u64, Vec::with_capacity(512));
        for _ in 0..header.objects {
            total = self
                .stage_manifest_entry(input, header, output, &mut line, (&mut previous, total))
                .await?;
        }
        if read_line(input, &mut line).await?
            || i64::try_from(total).ok() != Some(header.logical_bytes)
        {
            return Err(Error::Unproved);
        }
        Ok(())
    }
    async fn stage_manifest_entry(
        &self,
        input: &mut (impl AsyncBufReadExt + Unpin),
        header: &ManifestHeader,
        output: &Path,
        line: &mut Vec<u8>,
        (previous, total): (&mut Option<Uuid>, u64),
    ) -> Res<u64> {
        expect_line(input, line).await?;
        let item = ManifestObject::parse(
            line,
            header.version,
            header.generation,
            self.recovery.bucket(),
            previous,
        )?;
        if !item.source.is_final_managed() && !item.source.key().starts_with("trash/held/") {
            return Err(Error::Unproved);
        }
        self.stage_file(&item.backup, &output.join(item.id.to_string()))
            .await?;
        total
            .checked_add(item.backup.proof.bytes)
            .ok_or(Error::Unproved)
    }

    async fn stage_file(&self, object: &StoredObject, path: &Path) -> Res<()> {
        let mut file = create_private(path).await?;
        self.recovery.download(object, &mut file).await?;
        file.sync_all().await.map_err(unproved)
    }
}
