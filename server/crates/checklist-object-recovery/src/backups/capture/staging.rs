use futures_util::TryStreamExt;
use sqlx::PgConnection;
use std::path::Path;
use tokio::io::AsyncBufReadExt;
use uuid::Uuid;

use super::super::FileProof;
use super::{
    CAPTURE_TIMEOUT, Captures, Error, Locator, MAX_CAPTURE_OBJECTS, StoredObject,
    manifest::{ManifestHeader, ManifestObject, read_line},
    primary,
    spool::{create_private, file_reader, sync_parent},
};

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

    /// Match the restored inventory to the authenticated manifest in order.
    /// Stream both sides so verification does not accumulate object metadata.
    pub async fn verify_inventory(
        &self,
        db: &mut PgConnection,
        directory: &Path,
    ) -> Result<(), Error> {
        let mut manifest = file_reader(&directory.join("manifest.ndjson")).await?;
        read_line(&mut manifest).await?.ok_or(Error::Unproved)?;
        let mut inventory = sqlx::query_as::<_, (Uuid, String, String, i64, Vec<u8>)>(
            "SELECT id,bucket,CASE WHEN state='trashed' THEN trash_key ELSE object_key END,
                    size::bigint,sha256::bytea FROM checklist.objects
             WHERE bucket_role='managed' AND state IN ('available','trashed') ORDER BY id",
        )
        .fetch(db);
        for _ in 0..self.object_count {
            let line = read_line(&mut manifest).await?.ok_or(Error::Unproved)?;
            let item: ManifestObject =
                serde_json::from_slice(&line).map_err(|_| Error::Unproved)?;
            let (id, bucket, key, size, digest) =
                inventory.try_next().await?.ok_or(Error::Unproved)?;
            if id != item.id
                || bucket != item.source.bucket()
                || key != item.source.key()
                || u64::try_from(size).ok() != Some(item.backup.proof.bytes)
                || digest != item.backup.proof.sha256
            {
                return Err(Error::Unproved);
            }
        }
        if inventory.try_next().await?.is_some() || read_line(&mut manifest).await?.is_some() {
            return Err(Error::Unproved);
        }
        Ok(())
    }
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
    ) -> Result<StagedRecovery, Error> {
        tokio::time::timeout(
            CAPTURE_TIMEOUT,
            self.stage_recovery_inner(operation, generation, output),
        )
        .await
        .map_err(|_| Error::Unproved)?
    }

    async fn stage_recovery_inner(
        &self,
        operation: Uuid,
        generation: Uuid,
        output: &Path,
    ) -> Result<StagedRecovery, Error> {
        let (manifest, captured_at) = self.restore_manifest(operation, generation).await?;
        let mut builder = tokio::fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(output).await.map_err(|_| Error::Unproved)?;
        let path = output.join("manifest.ndjson");
        self.stage_file(&manifest, &path).await?;
        let mut input = file_reader(&path).await?;
        let header: ManifestHeader =
            serde_json::from_slice(&read_line(&mut input).await?.ok_or(Error::Unproved)?)
                .map_err(|_| Error::Unproved)?;
        if header.format != "checklist-store-snapshot"
            || header.version != 1
            || header.generation != generation
            || !(0..=MAX_CAPTURE_OBJECTS).contains(&header.objects)
            || !header
                .database
                .locator
                .key()
                .starts_with(&format!("system/backups/{generation}/database/"))
        {
            return Err(Error::Unproved);
        }
        self.stage_file(&header.database, &output.join("database.pg"))
            .await?;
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
        })
    }

    async fn restore_manifest(
        &self,
        operation: Uuid,
        generation: Uuid,
    ) -> Result<(StoredObject, time::OffsetDateTime), Error> {
        let mut tx = self.primary.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (bucket,key,size,digest,captured_at):(String,String,i64,Vec<u8>,time::OffsetDateTime)=sqlx::query_as(
            "SELECT m.bucket,m.object_key,m.size::bigint,m.sha256::bytea,g.created_at
             FROM checklist.backup_generations g JOIN checklist.objects m ON m.id=g.manifest_object
             JOIN checklist.operations o ON o.id=$2 AND o.incarnation=$3 AND o.state='running'
             JOIN checklist.storage_holds h ON h.object_id=m.id AND h.state='active'
                  AND h.kind='restore_backup' AND h.id='restore:'||o.id::text AND h.owner_reference_id=g.id
             WHERE g.id=$1 AND g.state='complete' AND g.verified_at IS NOT NULL AND g.manifest_sha256=m.sha256
                   AND m.bucket_role='operator_recovery' AND m.state='available' AND m.provider_version IS NULL
                   AND o.method IN ('restore_create','restore_preview')
                   AND (h.expires_at IS NULL OR h.expires_at>clock_timestamp())",
        ).bind(generation.to_string()).bind(operation).bind(self.incarnation)
            .fetch_optional(&mut *tx).await?.ok_or(Error::Forbidden)?;
        tx.commit().await?;
        let locator = Locator::new(&bucket, &key)?;
        if !key.starts_with(&format!("system/backups/{generation}/manifest/")) {
            return Err(Error::Unproved);
        }
        let manifest = StoredObject {
            locator,
            proof: FileProof {
                bytes: size.try_into().map_err(|_| Error::Unproved)?,
                sha256: digest.try_into().map_err(|_| Error::Unproved)?,
            },
        };
        Ok((manifest, captured_at))
    }

    async fn stage_managed_files(
        &self,
        input: &mut (impl AsyncBufReadExt + Unpin),
        header: &ManifestHeader,
        output: &Path,
    ) -> Result<(), Error> {
        let generation = header.generation;
        let mut previous = None;
        let mut total = 0u64;
        for _ in 0..header.objects {
            let line = read_line(input).await?.ok_or(Error::Unproved)?;
            let item: ManifestObject =
                serde_json::from_slice(&line).map_err(|_| Error::Unproved)?;
            if previous.is_some_and(|id| id >= item.id)
                || item.backup.locator.key()
                    != format!("system/backups/{generation}/managed/{}", item.id)
                || (!item.source.is_final_managed()
                    && !item.source.key().starts_with("trash/held/"))
            {
                return Err(Error::Unproved);
            }
            let part = output.join(item.id.to_string());
            self.stage_file(&item.backup, &part).await?;
            previous = Some(item.id);
            total = total
                .checked_add(item.backup.proof.bytes)
                .ok_or(Error::Unproved)?;
        }
        if read_line(input).await?.is_some()
            || i64::try_from(total).ok() != Some(header.logical_bytes)
        {
            return Err(Error::Unproved);
        }
        Ok(())
    }

    async fn stage_file(&self, object: &StoredObject, path: &Path) -> Result<(), Error> {
        let mut file = create_private(path).await?;
        self.recovery.download(object, &mut file).await?;
        file.sync_all().await.map_err(|_| Error::Unproved)
    }
}
