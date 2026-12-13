use checklist_object_operations::backups::read_proof;
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, Postgres, Transaction, types::Json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use uuid::Uuid;

use super::{
    Captures, Error, FileProof, MAX_CAPTURE_OBJECTS, StoredObject, primary,
    spool::{attempt_path, create_private, retire_spool, sync_parent},
};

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
    ) -> impl Future<Output = Result<(), Error>> + Send + 'a;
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
    ) -> Result<(), Error> {
        let mut child = tokio::process::Command::new(&self.program)
            .env_clear()
            .env("PGSERVICEFILE", &self.service_file)
            .env("PGSERVICE", &self.service)
            .args([
                "--no-password",
                "--format=custom",
                "--no-owner",
                "--no-privileges",
                "--snapshot",
                snapshot,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| Error::Unproved)?;
        let mut stdout = child.stdout.take().ok_or(Error::Unproved)?;
        tokio::io::copy(&mut stdout, output)
            .await
            .map_err(|_| Error::Unproved)?;
        if child.wait().await.map_err(|_| Error::Unproved)?.success() {
            Ok(())
        } else {
            Err(Error::Unproved)
        }
    }
}

impl Captures {
    pub(super) async fn freeze(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        path: &Path,
        writer: &impl SnapshotWriter,
    ) -> Result<(), Error> {
        let id = operation.to_string();
        let mut tx = db
            .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
            .await?;
        primary(&mut tx, self.incarnation).await?;
        sqlx::query(
            "SELECT 1 FROM checklist.backup_capture_barriers WHERE backup_id=$1 AND state='draining' FOR UPDATE",
        ).bind(&id).fetch_optional(&mut *tx).await?.ok_or(Error::Changed)?;
        let in_flight:bool=sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.object_removal_intents
                           WHERE state='admitted' OR (release_verified_at IS NOT NULL AND released_at IS NULL))",
        ).fetch_one(&mut *tx).await?;
        if in_flight {
            return Err(Error::CaptureBlocked);
        }
        let (head, snapshot): (i64, String) = sqlx::query_as(
            "SELECT event_head,pg_export_snapshot() FROM checklist.installation WHERE singleton",
        )
        .fetch_one(&mut *tx)
        .await?;

        let (objects, logical_bytes, projects) = self.snapshot_bounds(&mut tx).await?;
        retire_spool(path).await?;
        let database_part = Uuid::new_v4();
        let database_proof = self
            .write_dump(path, database_part, writer, &snapshot)
            .await?;
        let database = StoredObject {
            locator: self.recovery.locator(&format!(
                "system/backups/{operation}/database/{database_part}"
            ))?,
            proof: database_proof,
        };
        let metadata = CaptureMetadata {
            incarnation: self.incarnation,
            event_head: head,
            projects,
            objects,
            logical_bytes,
            database,
        };
        pin_snapshot(&mut tx, &id, database_part, &metadata).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn snapshot_bounds(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<(i64, i64, Vec<String>), Error> {
        // Bound count and byte totals independently before any object dispatch.
        // No SQL path silently drops a reachable or unsupported locator.
        let (objects,logical_bytes,invalid):(i64,i64,bool)=sqlx::query_as(
            "SELECT count(*),coalesce(sum(size),0)::bigint,
                    coalesce(bool_or(bucket<>$1 OR provider_version IS NOT NULL OR
                     (state='trashed' AND (trash_key IS NULL OR trash_provider_version IS NOT NULL))),false)
             FROM (SELECT * FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed')
                   LIMIT $2) candidate",
        ).bind(self.managed.bucket()).bind(MAX_CAPTURE_OBJECTS+1).fetch_one(&mut **tx).await?;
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
            || serde_json::to_vec(&projects)
                .map_err(|_| Error::Unproved)?
                .len()
                > 64 * 1024
        {
            return Err(Error::Unproved);
        }
        Ok((objects, logical_bytes, projects))
    }

    async fn write_dump(
        &self,
        path: &Path,
        database_part: Uuid,
        writer: &impl SnapshotWriter,
        snapshot: &str,
    ) -> Result<FileProof, Error> {
        let staged = attempt_path(path, database_part)?;
        let mut encrypted = create_private(&staged).await?;
        {
            let mut output = self.recovery.spool_writer(&mut encrypted).await?;
            writer.write(snapshot, &mut output).await?;
            output.shutdown().await.map_err(|_| Error::Unproved)?;
        }
        encrypted.sync_all().await.map_err(|_| Error::Unproved)?;
        drop(encrypted);
        sync_parent(&staged).await?;
        let mut file = self.open_spool(&staged).await?;
        let mut magic = [0; 5];
        file.read_exact(&mut magic)
            .await
            .map_err(|_| Error::Unproved)?;
        if &magic != b"PGDMP" {
            return Err(Error::Unproved);
        }
        read_proof(magic.as_slice().chain(file)).await
    }
}

async fn pin_snapshot(
    tx: &mut Transaction<'_, Postgres>,
    id: &str,
    database_part: Uuid,
    metadata: &CaptureMetadata,
) -> Result<(), Error> {
    let pinned=sqlx::query(
        "INSERT INTO checklist.backup_capture_locators(backup_id,object_id,size,sha256,locator)
             SELECT $1,id,size,sha256,jsonb_build_object('bucket',bucket,'key',
                    CASE WHEN state='trashed' THEN trash_key ELSE object_key END)
             FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed')",
    ).bind(id).execute(&mut **tx).await?.rows_affected();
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
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.objects(id,object_series_id,kind,revision,object_version,bucket,bucket_role,
                   object_key,display_name,size,sha256,state,created_at,updated_at)
         VALUES($1,$1,'backup',1,1,$2,'operator_recovery',$3,'backup',$4,$5,'verifying',clock_timestamp(),clock_timestamp())",
    ).bind(id).bind(object.locator.bucket()).bind(object.locator.key())
        .bind(i64::try_from(object.proof.bytes).map_err(|_|Error::Unproved)?).bind(object.proof.sha256.as_slice())
        .execute(&mut **tx).await?;
    Ok(())
}
