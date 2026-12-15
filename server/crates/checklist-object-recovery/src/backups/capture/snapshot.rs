use super::{
    Captures, Error, FileProof, MANIFEST_BUFFER_BYTES, MAX_CAPTURE_OBJECTS, Res, StoredObject,
    primary,
    spool::{attempt_path, create_private, retire_spool, sync_parent},
    unproved,
};
use checklist_object_operations::backups::evict_page_cache;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, Postgres, Transaction, types::Json};
use std::{
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    task::{Context, Poll},
};
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CaptureMetadata {
    pub(super) incarnation: Uuid,
    pub(super) event_head: i64,
    pub(super) projects: Vec<String>,
    pub(super) objects: i64,
    pub(super) logical_bytes: i64,
    pub(super) database: StoredObject,
}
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
        let mut stdout = child.stdout.take().ok_or(Error::Unproved)?;
        tokio::io::copy(&mut stdout, output)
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
        let id = operation.to_string();
        let mut tx = db
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        primary(&mut tx, self.incarnation).await?;
        sqlx::query("SELECT 1 FROM checklist.backup_capture_barriers WHERE backup_id=$1 AND state='draining' FOR UPDATE")
            .bind(&id).fetch_optional(&mut *tx).await?.ok_or(Error::Changed)?;
        let in_flight: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.object_removal_intents
                           WHERE state='admitted' OR (release_verified_at IS NOT NULL AND released_at IS NULL))",
        ).fetch_one(&mut *tx).await?;
        if in_flight {
            return Err(Error::CaptureBlocked);
        }
        let (event_head, snapshot): (i64, String) = sqlx::query_as(
            "SELECT event_head,pg_export_snapshot() FROM checklist.installation WHERE singleton",
        )
        .fetch_one(&mut *tx)
        .await?;
        let (objects, logical_bytes, projects) = self.snapshot_bounds(&mut tx).await?;
        retire_spool(path).await?;
        let database_part = Uuid::new_v4();
        let proof = self
            .write_dump(path, database_part, writer, &snapshot)
            .await?;
        let locator = self.recovery.locator(&format!(
            "system/backups/{operation}/database/{database_part}"
        ))?;
        let metadata = CaptureMetadata {
            incarnation: self.incarnation,
            event_head,
            projects,
            objects,
            logical_bytes,
            database: StoredObject { locator, proof },
        };
        pin_snapshot(&mut tx, &id, database_part, &metadata).await?;
        tx.commit().await?;
        Ok(())
    }
    async fn snapshot_bounds(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Res<(i64, i64, Vec<String>)> {
        // Bound count and byte totals independently before any object dispatch.
        // No SQL path silently drops a reachable or unsupported locator.
        let (objects, logical_bytes, invalid): (i64, i64, bool) = sqlx::query_as(
            "SELECT count(*),coalesce(sum(size),0)::bigint,
                    coalesce(bool_or(bucket<>$1 OR provider_version IS NOT NULL OR
                     (state='trashed' AND (trash_key IS NULL OR trash_provider_version IS NOT NULL))),false)
             FROM (SELECT * FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed')
                   LIMIT $2) candidate",
        ).bind(self.managed.bucket()).bind(MAX_CAPTURE_OBJECTS + 1).fetch_one(&mut **tx).await?;
        if objects > MAX_CAPTURE_OBJECTS {
            return Err(Error::CaptureObjectCapacity);
        }
        if invalid {
            return Err(Error::Unproved);
        }
        let projects: Vec<String> =
            sqlx::query_scalar("SELECT id::text FROM checklist.projects ORDER BY id LIMIT 4097")
                .fetch_all(&mut **tx)
                .await?;
        if projects.len() > 4096
            || serde_json::to_vec(&projects).map_err(unproved)?.len() > 64 * 1024
        {
            return Err(Error::Unproved);
        }
        Ok((objects, logical_bytes, projects))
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
    inner: BufWriter<W>,
    hash: ring::digest::Context,
    bytes: u64,
    magic: [u8; 5],
}
impl<W: AsyncWrite + Unpin> DumpProofWriter<W> {
    fn new(inner: W) -> Self {
        Self {
            inner: BufWriter::with_capacity(MANIFEST_BUFFER_BYTES, inner),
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
async fn pin_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    database_part: Uuid,
    metadata: &CaptureMetadata,
) -> Res<()> {
    let pinned = sqlx::query(
        "INSERT INTO checklist.backup_capture_locators(backup_id,object_id,size,sha256,locator)
         SELECT $1,id,size,sha256,jsonb_build_object('bucket',bucket,'key',
                CASE WHEN state='trashed' THEN trash_key ELSE object_key END)
         FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed')",
    )
    .bind(id)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    if pinned != metadata.objects as u64 {
        return Err(Error::Unproved);
    }
    reserve_recovery(tx, database_part, &metadata.database).await?;
    sqlx::query(
        "UPDATE checklist.backup_capture_barriers SET state='capturing',source_head=$2,
                source_snapshot_digest=$3,database_part=$4,capture_metadata=$5
         WHERE backup_id=$1 AND state='draining'",
    )
    .bind(id)
    .bind(metadata.event_head)
    .bind(metadata.database.proof.sha256.as_slice())
    .bind(database_part)
    .bind(Json(metadata))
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
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
                   object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,'backup',1,1,$2,'operator_recovery',$3,'backup',$4,$5,'verifying',clock_timestamp(),clock_timestamp())",
    )
    .bind(id).bind(object.locator.bucket()).bind(object.locator.key())
    .bind(size).bind(object.proof.sha256.as_slice()).execute(&mut **tx).await?;
    Ok(())
}
