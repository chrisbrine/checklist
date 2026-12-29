use super::{
    Captures, Error, FileProof, MANIFEST_BUFFER_BYTES, MAX_CAPTURE_OBJECTS, Res, StoredObject,
    primary,
    spool::{attempt_path, create_private, retire_spool, sync_parent},
    unproved,
};
use checklist_object_delta::incremental::{CaptureMetadata, freeze_incremental};
use checklist_object_operations::backups::evict_page_cache;
use sqlx::{Connection, PgConnection, Postgres, Transaction, types::Json};
use std::{
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    task::{Context, Poll},
};
use tokio::io::{AsyncWrite, AsyncWriteExt, BufReader};
use uuid::Uuid;

/// The snapshot token is valid only while the same primary transaction lives.
/// The trusted provider must write a custom-format, full PostgreSQL dump from it.
pub trait SnapshotWriter {
    fn write<'a>(
        &'a self,
        snapshot: &'a str,
        output: &'a mut (impl AsyncWrite + Unpin + Send),
    ) -> impl Future<Output = Res<()>> + Send + 'a;
}

/// Connection parameters come from an operator-owned libpq service file.
/// Neither DSNs nor credentials are put on the command line or logged.
pub struct PgDump {
    pub program: PathBuf,
    pub service_file: PathBuf,
    pub service: String,
}

impl SnapshotWriter for PgDump {
    async fn write(
        &self,
        snapshot: &str,
        output: &mut (impl AsyncWrite + Unpin + Send),
    ) -> Res<()> {
        let args = [
            "--no-password",
            "--format=custom",
            "--no-owner",
            "--no-privileges",
            "--snapshot",
            snapshot,
        ];
        let mut child = tokio::process::Command::new(&self.program)
            .env_clear()
            .envs([
                ("PGSERVICEFILE", self.service_file.as_os_str()),
                ("PGSERVICE", self.service.as_ref()),
            ])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(unproved)?;
        let stdout = child.stdout.take().ok_or(Error::Unproved)?;
        let mut reader = BufReader::with_capacity(MANIFEST_BUFFER_BYTES, stdout);
        tokio::io::copy_buf(&mut reader, output)
            .await
            .map_err(unproved)?;
        let ok = child.wait().await.map_err(unproved)?.success();
        ok.then_some(()).ok_or(Error::Unproved)
    }
}

impl Captures {
    pub(super) async fn freeze(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        path: &Path,
        writer: &impl SnapshotWriter,
    ) -> Res<()> {
        if let Some(cfg) = &self.wal_config {
            self.freeze_wal(db, operation, path, cfg).await
        } else {
            self.freeze_logical(db, operation, path, writer).await
        }
    }

    async fn freeze_logical(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        path: &Path,
        writer: &impl SnapshotWriter,
    ) -> Res<()> {
        let id = operation.to_string();
        let mut tx = db
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        self.prepare_draining(&mut tx, &id).await?;
        let (event_head, snapshot): (i64, String) = sqlx::query_as(
            "SELECT event_head,pg_export_snapshot() FROM checklist.installation WHERE singleton",
        )
        .fetch_one(&mut *tx)
        .await?;
        let freeze =
            freeze_incremental(&mut tx, &id, self.managed.bucket(), MAX_CAPTURE_OBJECTS).await?;
        retire_spool(path).await?;
        let database_part = Uuid::new_v4();
        let proof = self
            .write_dump(path, database_part, writer, &snapshot)
            .await?;
        let locator = self.recovery.locator(&format!(
            "system/backups/{operation}/database/{database_part}"
        ))?;
        let metadata = CaptureMetadata::from_freeze(
            self.incarnation,
            event_head,
            freeze,
            StoredObject { locator, proof },
            ("logical_pg_dump", None, None, 0),
        );
        commit_capturing(&mut tx, &id, database_part, &metadata).await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn prepare_draining(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        id: &str,
    ) -> Res<()> {
        primary(tx, self.incarnation).await?;
        let in_flight: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.object_removal_intents
                           WHERE state='admitted' OR (release_verified_at IS NOT NULL AND released_at IS NULL))",
        )
        .fetch_one(&mut **tx)
        .await?;
        if in_flight {
            return Err(Error::CaptureBlocked);
        }
        lock_and_clear_draining(tx, id).await
    }

    async fn write_dump(
        &self,
        path: &Path,
        part: Uuid,
        writer: &impl SnapshotWriter,
        snapshot: &str,
    ) -> Res<FileProof> {
        let staged = attempt_path(path, part)?;
        let mut encrypted = create_private(&staged).await?;
        let mut output = DumpProofWriter::new(self.recovery.spool_writer(&mut encrypted).await?);
        writer.write(snapshot, &mut output).await?;
        output.shutdown().await.map_err(unproved)?;
        let proof = output.finish()?;
        encrypted.sync_all().await.map_err(unproved)?;
        evict_page_cache(&encrypted);
        drop(encrypted);
        sync_parent(&staged).await?;
        Ok(proof)
    }
}

struct DumpProofWriter<W> {
    inner: W,
    hash: ring::digest::Context,
    bytes: u64,
    magic: [u8; 5],
}

impl<W: AsyncWrite + Unpin> DumpProofWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner,
            hash: ring::digest::Context::new(&ring::digest::SHA256),
            bytes: 0,
            magic: [0; 5],
        }
    }

    fn finish(self) -> Res<FileProof> {
        if self.bytes < 5 || &self.magic != b"PGDMP" {
            return Err(Error::Unproved);
        }
        let sha256 = self.hash.finish().as_ref().try_into().map_err(unproved)?;
        Ok(FileProof {
            bytes: self.bytes,
            sha256,
        })
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for DumpProofWriter<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let n = std::task::ready!(Pin::new(&mut this.inner).poll_write(cx, buf))?;
        let slice = &buf[..n];
        if this.bytes < 5 {
            let off = this.bytes as usize;
            let take = (5 - off).min(n);
            this.magic[off..off + take].copy_from_slice(&slice[..take]);
        }
        this.hash.update(slice);
        this.bytes += n as u64;
        Poll::Ready(Ok(n))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub(super) async fn lock_and_clear_draining(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
) -> Res<()> {
    sqlx::query(
        "SELECT 1 FROM checklist.backup_capture_barriers
         WHERE backup_id=$1 AND state='draining' FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(Error::Changed)?;
    for sql in [
        "DELETE FROM checklist.backup_capture_locators WHERE backup_id=$1::checklist.entity_id",
        "DELETE FROM checklist.backup_generation_deltas WHERE backup_id=$1::checklist.entity_id",
        "DELETE FROM checklist.backup_objects WHERE backup_id=$1::checklist.entity_id",
    ] {
        sqlx::query(sql).bind(id).execute(&mut **tx).await?;
    }
    Ok(())
}

pub(super) async fn commit_capturing(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    database_part: Uuid,
    metadata: &CaptureMetadata,
) -> Res<()> {
    reserve_recovery(tx, database_part, &metadata.database).await?;
    sqlx::query(include_str!("mark_capturing.sql"))
        .bind(id)
        .bind(metadata.event_head)
        .bind(metadata.database.proof.sha256.as_slice())
        .bind(database_part)
        .bind(Json(metadata))
        .execute(&mut **tx)
        .await?;
    sqlx::query(
        "UPDATE checklist.backup_generations
         SET end_lsn = $2, base_backup_name = $3
         WHERE id = $1 AND state = 'capturing'",
    )
    .bind(id)
    .bind(&metadata.end_lsn)
    .bind(&metadata.base_backup_name)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(super) async fn reserve_recovery(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    object: &StoredObject,
) -> Res<()> {
    let size = i64::try_from(object.proof.bytes).map_err(unproved)?;
    sqlx::query(include_str!("reserve_recovery.sql"))
        .bind(id)
        .bind(object.locator.bucket())
        .bind(object.locator.key())
        .bind(size)
        .bind(object.proof.sha256.as_slice())
        .execute(&mut **tx)
        .await?;
    Ok(())
}
