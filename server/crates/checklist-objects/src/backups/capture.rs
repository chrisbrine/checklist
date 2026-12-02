use super::{Error, ExactStorage, FileProof, StoredObject, bytes::read_proof};
use crate::{
    backend::Locator,
    cleanup::{exclusive_effect, lock, primary},
};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, PgPool, Postgres, Transaction, types::Json};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use uuid::Uuid;

const PAGE: i64 = 128;
const MAX_CAPTURE_OBJECTS: i64 = 500_000;
const MAX_MANIFEST_LINE: u64 = 16 * 1024;
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(1800);

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CaptureMetadata {
    incarnation: Uuid,
    event_head: i64,
    projects: Vec<String>,
    objects: i64,
    logical_bytes: i64,
    database: StoredObject,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestHeader {
    format: String,
    version: u32,
    generation: Uuid,
    incarnation: Uuid,
    event_head: i64,
    objects: i64,
    logical_bytes: i64,
    database: StoredObject,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestObject {
    id: Uuid,
    source: Locator,
    backup: StoredObject,
}

#[derive(sqlx::FromRow)]
struct Captured {
    object_id: Uuid,
    locator: Json<Locator>,
    size: i64,
    sha256: Vec<u8>,
    dispatch_at: Option<time::OffsetDateTime>,
    copied: bool,
}

#[derive(sqlx::FromRow)]
struct ManifestProofRow {
    object_id: Uuid,
    source: Json<Locator>,
    locator: String,
    size: i64,
    sha256: Vec<u8>,
}

impl Captured {
    fn source(&self) -> Result<StoredObject, Error> {
        Ok(StoredObject {
            locator: self.locator.0.clone(),
            proof: FileProof {
                bytes: self.size.try_into().map_err(|_| Error::Unproved)?,
                sha256: self
                    .sha256
                    .as_slice()
                    .try_into()
                    .map_err(|_| Error::Unproved)?,
            },
        })
    }
}

/// The snapshot token is valid only while the same primary transaction lives.
/// The trusted provider must write a custom-format, full PostgreSQL dump from it.
pub trait SnapshotWriter {
    fn write<'a>(
        &'a self,
        snapshot: &'a str,
        output: &'a Path,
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
    async fn write(&self, snapshot: &str, output: &Path) -> Result<(), Error> {
        let file = create_private(output).await?;
        let ok = tokio::process::Command::new(&self.program)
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
            .stdout(Stdio::from(file.into_std().await))
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await
            .map_err(|_| Error::Unproved)?
            .success();
        if ok { Ok(()) } else { Err(Error::Unproved) }
    }
}

/// Captures use a private backup root and an operator-owned scratch directory.
/// This worker has no signing or client route.
pub struct Captures {
    primary: PgPool,
    incarnation: Uuid,
    managed: ExactStorage,
    recovery: ExactStorage,
}

pub struct CaptureFiles<'a> {
    pub database: &'a Path,
    pub manifest: &'a Path,
}

pub struct VerifiedCapture {
    pub manifest_object: Uuid,
    pub manifest_sha256: [u8; 32],
    pub object_count: i64,
    pub logical_bytes: i64,
    pub captured_project_ids: Vec<String>,
}

impl Captures {
    pub fn new(
        primary: PgPool,
        incarnation: Uuid,
        managed: ExactStorage,
        recovery: ExactStorage,
    ) -> Result<Self, Error> {
        if managed.is_backup_root()
            || !recovery.is_backup_root()
            || managed.bucket() == recovery.bucket()
        {
            return Err(Error::Forbidden);
        }
        Ok(Self {
            primary,
            incarnation,
            managed,
            recovery,
        })
    }

    /// Commit the coarse fence first. Previously admitted effects stay
    /// eligible for exact reconciliation. They must drain before snapshot.
    pub async fn begin(&self, operation: Uuid) -> Result<(), Error> {
        let mut tx = self.primary.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        let id = operation.to_string();
        let running: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.operations WHERE id=$1 AND incarnation=$2
                           AND method='backup_create' AND state='running')",
        )
        .bind(operation)
        .bind(self.incarnation)
        .fetch_one(&mut *tx)
        .await?;
        if !running {
            return Err(Error::Forbidden);
        }
        let other: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.backup_capture_barriers
                           WHERE backup_id<>$1 AND state IN ('draining','capturing'))",
        )
        .bind(&id)
        .fetch_one(&mut *tx)
        .await?;
        if other {
            return Err(Error::Busy);
        }
        sqlx::query(
            "INSERT INTO checklist.backup_generations(id,revision,state,created_at)
             VALUES($1,1,'capturing',clock_timestamp()) ON CONFLICT(id) DO NOTHING",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO checklist.backup_capture_barriers(backup_id,state) VALUES($1,'draining')
             ON CONFLICT(backup_id) DO NOTHING",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// A draining generation can retry the snapshot with a fresh private file.
    /// A capturing generation can only resume the original committed dump.
    pub async fn materialize(
        &self,
        operation: Uuid,
        files: CaptureFiles<'_>,
        writer: &impl SnapshotWriter,
    ) -> Result<VerifiedCapture, Error> {
        tokio::time::timeout(CAPTURE_TIMEOUT, self.run(operation, files, writer))
            .await
            .map_err(|_| Error::Unproved)?
    }

    async fn run(
        &self,
        operation: Uuid,
        files: CaptureFiles<'_>,
        writer: &impl SnapshotWriter,
    ) -> Result<VerifiedCapture, Error> {
        let mut db = exclusive_effect(&self.primary, operation).await?;
        let id = operation.to_string();
        let state: String = sqlx::query_scalar(
            "SELECT state FROM checklist.backup_capture_barriers WHERE backup_id=$1",
        )
        .bind(&id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Missing)?;
        if state == "draining" {
            self.freeze(&mut db, operation, files.database, writer)
                .await?;
        } else if state != "capturing" {
            return Err(Error::Changed);
        }

        let (database_id, Json(metadata)): (Uuid, Json<CaptureMetadata>) = sqlx::query_as(
            "SELECT database_part,capture_metadata FROM checklist.backup_capture_barriers
             WHERE backup_id=$1 AND state='capturing'",
        )
        .bind(&id)
        .fetch_one(&mut *db)
        .await?;
        let staged = attempt_path(files.database, database_id)?;
        let staged_ready = path_exists(&staged).await?;
        let dump = if staged_ready {
            staged.as_path()
        } else {
            files.database
        };
        if read_proof(file_reader(dump).await?).await? != metadata.database.proof {
            return Err(Error::Unproved);
        }
        if staged_ready {
            complete_file(dump, files.database).await?;
        }
        self.publish_file(
            &mut db,
            &id,
            database_id,
            files.database,
            &metadata.database,
            "database",
        )
        .await?;

        let header = ManifestHeader {
            format: "checklist-store-snapshot".into(),
            version: 1,
            generation: operation,
            incarnation: metadata.incarnation,
            event_head: metadata.event_head,
            objects: metadata.objects,
            logical_bytes: metadata.logical_bytes,
            database: metadata.database,
        };
        let staged = attempt_path(files.manifest, Uuid::new_v4())?;
        let mut manifest = create_private(&staged).await?;
        write_line(&mut manifest, &header).await?;
        let mut after = None;
        let mut observed = 0i64;
        loop {
            let batch:Vec<Captured>=sqlx::query_as(
                "SELECT c.object_id,c.locator::jsonb,c.size::bigint,c.sha256::bytea,c.dispatch_at,
                        b.object_id IS NOT NULL AS copied
                 FROM checklist.backup_capture_locators c LEFT JOIN checklist.backup_objects b
                   ON (b.backup_id,b.object_id)=(c.backup_id,c.object_id)
                 WHERE c.backup_id=$1 AND c.released_at IS NULL AND ($2::uuid IS NULL OR c.object_id>$2)
                 ORDER BY c.object_id LIMIT $3",
            ).bind(&id).bind(after).bind(PAGE).fetch_all(&mut *db).await?;
            if batch.is_empty() {
                break;
            }
            for entry in batch {
                let source = entry.source()?;
                let target = StoredObject {
                    locator: self.recovery.locator(&format!(
                        "system/backups/{operation}/managed/{}",
                        entry.object_id
                    ))?,
                    proof: source.proof,
                };
                if entry.dispatch_at.is_none() {
                    let mut tx = db.begin().await?;
                    primary(&mut tx, self.incarnation).await?;
                    let changed=sqlx::query(
                        "UPDATE checklist.backup_capture_locators SET dispatch_at=clock_timestamp()
                         WHERE backup_id=$1 AND object_id=$2 AND released_at IS NULL AND dispatch_at IS NULL",
                    ).bind(&id).bind(entry.object_id).execute(&mut *tx).await?.rows_affected();
                    if changed != 1 {
                        return Err(Error::Changed);
                    }
                    tx.commit().await?;
                }
                if self.recovery.absent(&target.locator).await? {
                    self.managed
                        .copy_to(&source, &self.recovery, &target.locator)
                        .await?;
                } else {
                    self.recovery.verify(&target).await?;
                }
                if !entry.copied {
                    sqlx::query(
                        "INSERT INTO checklist.backup_objects(backup_id,object_id,sha256,size,locator,verified_at)
                         SELECT backup_id,object_id,sha256,size,$3,clock_timestamp()
                         FROM checklist.backup_capture_locators WHERE backup_id=$1 AND object_id=$2
                             AND dispatch_at IS NOT NULL AND released_at IS NULL",
                    ).bind(&id).bind(entry.object_id).bind(target.locator.key()).execute(&mut *db).await?;
                }
                write_line(
                    &mut manifest,
                    &ManifestObject {
                        id: entry.object_id,
                        source: source.locator,
                        backup: target,
                    },
                )
                .await?;
                after = Some(entry.object_id);
                observed += 1;
            }
        }
        if observed != metadata.objects {
            return Err(Error::Unproved);
        }
        manifest.sync_all().await.map_err(|_| Error::Unproved)?;
        drop(manifest);
        let manifest_proof = verify_manifest_file(&mut db, &staged, &header).await?;
        let manifest_object = reserve_manifest(
            &mut db,
            self.incarnation,
            &self.recovery,
            operation,
            manifest_proof,
        )
        .await?;
        complete_file(&staged, files.manifest).await?;
        let manifest_locator = self.recovery.locator(&format!(
            "system/backups/{operation}/manifest/{manifest_object}"
        ))?;
        self.publish_file(
            &mut db,
            &id,
            manifest_object,
            files.manifest,
            &StoredObject {
                locator: manifest_locator,
                proof: manifest_proof,
            },
            "manifest",
        )
        .await?;
        Ok(VerifiedCapture {
            manifest_object,
            manifest_sha256: manifest_proof.sha256,
            object_count: metadata.objects,
            logical_bytes: metadata.logical_bytes,
            captured_project_ids: metadata.projects,
        })
    }

    async fn freeze(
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

        // Bound count and byte totals independently before any object dispatch.
        // No SQL path silently drops a reachable or unsupported locator.
        let (objects,logical_bytes,invalid):(i64,i64,bool)=sqlx::query_as(
            "SELECT count(*),coalesce(sum(size),0)::bigint,
                    coalesce(bool_or(bucket<>$1 OR provider_version IS NOT NULL OR
                     (state='trashed' AND (trash_key IS NULL OR trash_provider_version IS NOT NULL))),false)
             FROM (SELECT * FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed')
                   LIMIT $2) candidate",
        ).bind(self.managed.bucket()).bind(MAX_CAPTURE_OBJECTS+1).fetch_one(&mut *tx).await?;
        if objects > MAX_CAPTURE_OBJECTS || invalid {
            return Err(Error::Unproved);
        }
        let projects: Vec<String> =
            sqlx::query_scalar("SELECT id::text FROM checklist.projects ORDER BY id LIMIT 4097")
                .fetch_all(&mut *tx)
                .await?;
        if projects.len() > 4096
            || serde_json::to_vec(&projects)
                .map_err(|_| Error::Unproved)?
                .len()
                > 64 * 1024
        {
            return Err(Error::Unproved);
        }
        let database_part = Uuid::new_v4();
        let staged = attempt_path(path, database_part)?;
        writer.write(&snapshot, &staged).await?;
        let mut file = file_reader(&staged).await?;
        let mut magic = [0; 5];
        file.read_exact(&mut magic)
            .await
            .map_err(|_| Error::Unproved)?;
        if &magic != b"PGDMP" {
            return Err(Error::Unproved);
        }
        file.get_ref()
            .sync_all()
            .await
            .map_err(|_| Error::Unproved)?;
        sync_parent(&staged).await?;
        let file = file_reader(&staged).await?;
        let database_proof = read_proof(file).await?;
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
        let pinned=sqlx::query(
            "INSERT INTO checklist.backup_capture_locators(backup_id,object_id,size,sha256,locator)
             SELECT $1,id,size,sha256,jsonb_build_object('bucket',bucket,'key',
                    CASE WHEN state='trashed' THEN trash_key ELSE object_key END)
             FROM checklist.objects WHERE bucket_role='managed' AND state IN ('available','trashed')",
        ).bind(&id).execute(&mut *tx).await?.rows_affected();
        if pinned != objects as u64 {
            return Err(Error::Unproved);
        }
        reserve_recovery(&mut tx, database_part, &metadata.database).await?;
        sqlx::query(
            "UPDATE checklist.backup_capture_barriers SET state='capturing',source_head=$2,
                source_snapshot_digest=$3,database_part=$4,capture_metadata=$5
             WHERE backup_id=$1 AND state='draining'",
        )
        .bind(id)
        .bind(head)
        .bind(database_proof.sha256.as_slice())
        .bind(database_part)
        .bind(Json(&metadata))
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn publish_file(
        &self,
        db: &mut PgConnection,
        id: &str,
        part: Uuid,
        path: &Path,
        object: &StoredObject,
        kind: &str,
    ) -> Result<(), Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let query = match kind {
            "database" => {
                "UPDATE checklist.backup_capture_barriers
                           SET database_dispatch_at=coalesce(database_dispatch_at,clock_timestamp())
                           WHERE backup_id=$1 AND state='capturing' AND database_part=$2"
            }
            "manifest" => {
                "UPDATE checklist.backup_capture_barriers
                           SET manifest_dispatch_at=coalesce(manifest_dispatch_at,clock_timestamp())
                           WHERE backup_id=$1 AND state='capturing' AND manifest_part=$2"
            }
            _ => return Err(Error::Unproved),
        };
        let exact: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.objects
               WHERE id=$1 AND bucket_role='operator_recovery' AND bucket=$2 AND object_key=$3
                 AND sha256=$4 AND size=$5 AND provider_version IS NULL
                 AND state IN ('verifying','available'))",
        )
        .bind(part)
        .bind(object.locator.bucket())
        .bind(object.locator.key())
        .bind(object.proof.sha256.as_slice())
        .bind(i64::try_from(object.proof.bytes).map_err(|_| Error::Unproved)?)
        .fetch_one(&mut *tx)
        .await?;
        if !exact {
            return Err(Error::Unproved);
        }
        let recorded = sqlx::query(query)
            .bind(id)
            .bind(part)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        if recorded != 1 {
            return Err(Error::Changed);
        }
        tx.commit().await?;
        if self.recovery.absent(&object.locator).await? {
            self.recovery
                .upload_file(&object.locator, path, object.proof)
                .await?;
        } else {
            self.recovery.verify(object).await?;
        }
        let changed = sqlx::query(
            "UPDATE checklist.objects SET state='available',updated_at=clock_timestamp()
             WHERE id=$1 AND bucket_role='operator_recovery' AND bucket=$2 AND object_key=$3
               AND sha256=$4 AND size=$5 AND state IN ('verifying','available')",
        )
        .bind(part)
        .bind(object.locator.bucket())
        .bind(object.locator.key())
        .bind(object.proof.sha256.as_slice())
        .bind(i64::try_from(object.proof.bytes).map_err(|_| Error::Unproved)?)
        .execute(db)
        .await?
        .rows_affected();
        if changed == 1 {
            Ok(())
        } else {
            Err(Error::Unproved)
        }
    }

    /// An explicit service abort after the original I/O has stopped. Aborted
    /// private parts stay quarantined for exact-locator retirement.
    pub async fn abort(&self, operation: Uuid) -> Result<(), Error> {
        let mut db = exclusive_effect(&self.primary, operation).await?;
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        let id = operation.to_string();
        let changed = sqlx::query(
            "UPDATE checklist.backup_capture_barriers SET state='aborted'
             WHERE backup_id=$1 AND state IN ('draining','capturing')",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(Error::Changed);
        }
        sqlx::query(
            "UPDATE checklist.backup_capture_locators SET released_at=clock_timestamp()
                     WHERE backup_id=$1 AND released_at IS NULL",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE checklist.backup_generations SET state='incomplete',revision=revision+1
                     WHERE id=$1 AND state='capturing'",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

async fn reserve_manifest(
    db: &mut PgConnection,
    incarnation: Uuid,
    storage: &ExactStorage,
    generation: Uuid,
    proof: FileProof,
) -> Result<Uuid, Error> {
    let mut tx = db.begin().await?;
    primary(&mut tx, incarnation).await?;
    let id = generation.to_string();
    let part: Option<Uuid> = sqlx::query_scalar(
        "SELECT manifest_part FROM checklist.backup_capture_barriers
         WHERE backup_id=$1 AND state='capturing' FOR UPDATE",
    )
    .bind(&id)
    .fetch_one(&mut *tx)
    .await?;
    let part = if let Some(part) = part {
        let exact: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.objects WHERE id=$1 AND sha256=$2 AND size=$3)",
        )
        .bind(part)
        .bind(proof.sha256.as_slice())
        .bind(i64::try_from(proof.bytes).map_err(|_| Error::Unproved)?)
        .fetch_one(&mut *tx)
        .await?;
        if !exact {
            return Err(Error::Unproved);
        }
        part
    } else {
        let part = Uuid::new_v4();
        let locator = storage.locator(&format!("system/backups/{generation}/manifest/{part}"))?;
        reserve_recovery(&mut tx, part, &StoredObject { locator, proof }).await?;
        sqlx::query(
            "UPDATE checklist.backup_capture_barriers SET manifest_part=$2 WHERE backup_id=$1",
        )
        .bind(&id)
        .bind(part)
        .execute(&mut *tx)
        .await?;
        part
    };
    tx.commit().await?;
    Ok(part)
}

async fn reserve_recovery(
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

async fn verify_manifest_file(
    db: &mut PgConnection,
    path: &Path,
    expected: &ManifestHeader,
) -> Result<FileProof, Error> {
    let mut file = file_reader(path).await?;
    let first = read_line(&mut file).await?.ok_or(Error::Unproved)?;
    let header: ManifestHeader = serde_json::from_slice(&first).map_err(|_| Error::Unproved)?;
    if serde_json::to_vec(&header).map_err(|_| Error::Unproved)?
        != serde_json::to_vec(expected).map_err(|_| Error::Unproved)?
    {
        return Err(Error::Unproved);
    }
    let id = header.generation.to_string();
    let mut ordinal = 0i64;
    let mut after = None;
    loop {
        let batch: Vec<ManifestProofRow> = sqlx::query_as(
            "SELECT c.object_id,c.locator::jsonb AS source,b.locator,b.size::bigint,b.sha256::bytea
             FROM checklist.backup_capture_locators c JOIN checklist.backup_objects b
                 ON (c.backup_id,c.object_id)=(b.backup_id,b.object_id)
             WHERE c.backup_id=$1 AND ($2::uuid IS NULL OR c.object_id>$2)
             ORDER BY c.object_id LIMIT $3",
        )
        .bind(&id)
        .bind(after)
        .bind(PAGE)
        .fetch_all(&mut *db)
        .await?;
        if batch.is_empty() {
            break;
        }
        for ManifestProofRow {
            object_id,
            source: Json(source),
            locator,
            size,
            sha256,
        } in batch
        {
            let line = read_line(&mut file).await?.ok_or(Error::Unproved)?;
            let row: ManifestObject = serde_json::from_slice(&line).map_err(|_| Error::Unproved)?;
            if row.id != object_id
                || row.source != source
                || row.backup.locator.key() != locator
                || row.backup.locator.bucket() != header.database.locator.bucket()
                || i64::try_from(row.backup.proof.bytes).ok() != Some(size)
                || row.backup.proof.sha256.as_slice() != sha256
            {
                return Err(Error::Unproved);
            }
            ordinal += 1;
            after = Some(object_id);
        }
    }
    if ordinal != header.objects || read_line(&mut file).await?.is_some() {
        return Err(Error::Unproved);
    }
    let file = tokio::fs::File::open(path)
        .await
        .map_err(|_| Error::Unproved)?;
    read_proof(file).await
}

pub(crate) async fn create_private(path: &Path) -> Result<tokio::fs::File, Error> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    options.open(path).await.map_err(|_| Error::Unproved)
}

fn attempt_path(path: &Path, attempt: Uuid) -> Result<PathBuf, Error> {
    let mut name = path.file_name().ok_or(Error::Unproved)?.to_os_string();
    name.push(format!(".partial-{attempt}"));
    Ok(path.with_file_name(name))
}

async fn path_exists(path: &Path) -> Result<bool, Error> {
    tokio::fs::try_exists(path)
        .await
        .map_err(|_| Error::Unproved)
}

async fn sync_parent(path: &Path) -> Result<(), Error> {
    let parent = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let dir = tokio::fs::File::open(parent)
        .await
        .map_err(|_| Error::Unproved)?;
    dir.sync_all().await.map_err(|_| Error::Unproved)
}

async fn complete_file(staged: &Path, complete: &Path) -> Result<(), Error> {
    tokio::fs::rename(staged, complete)
        .await
        .map_err(|_| Error::Unproved)?;
    sync_parent(complete).await
}

async fn file_reader(path: &Path) -> Result<BufReader<tokio::fs::File>, Error> {
    let mut options = tokio::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW);
    Ok(BufReader::new(
        options.open(path).await.map_err(|_| Error::Unproved)?,
    ))
}

async fn write_line(file: &mut tokio::fs::File, value: &impl Serialize) -> Result<(), Error> {
    let mut bytes = serde_json::to_vec(value).map_err(|_| Error::Unproved)?;
    bytes.push(b'\n');
    if bytes.len() as u64 > MAX_MANIFEST_LINE {
        return Err(Error::Unproved);
    }
    file.write_all(&bytes).await.map_err(|_| Error::Unproved)
}

async fn read_line(file: &mut (impl AsyncBufReadExt + Unpin)) -> Result<Option<Vec<u8>>, Error> {
    let mut line = Vec::new();
    let count = file
        .take(MAX_MANIFEST_LINE)
        .read_until(b'\n', &mut line)
        .await
        .map_err(|_| Error::Unproved)?;
    if count == 0 {
        return Ok(None);
    }
    if line.pop() != Some(b'\n') {
        return Err(Error::Unproved);
    }
    Ok(Some(line))
}

/// Private materialized recovery. It exposes only the operator's staged files.
/// 7Ab imports these into a separate, fenced database and managed bucket.
pub struct StagedRecovery {
    generation: Uuid,
    incarnation: Uuid,
    manifest_sha256: [u8; 32],
    event_head: i64,
    object_count: i64,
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
        let mut tx = self.primary.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (bucket,key,size,digest):(String,String,i64,Vec<u8>)=sqlx::query_as(
            "SELECT m.bucket,m.object_key,m.size::bigint,m.sha256::bytea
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
        let mut builder = tokio::fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(output).await.map_err(|_| Error::Unproved)?;
        let path = output.join("manifest.ndjson");
        self.recovery
            .download(&manifest, create_private(&path).await?)
            .await?;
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
        self.recovery
            .download(
                &header.database,
                create_private(&output.join("database.pg")).await?,
            )
            .await?;
        let mut previous = None;
        let mut total = 0u64;
        for _ in 0..header.objects {
            let line = read_line(&mut input).await?.ok_or(Error::Unproved)?;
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
            self.recovery
                .download(&item.backup, create_private(&part).await?)
                .await?;
            previous = Some(item.id);
            total = total
                .checked_add(item.backup.proof.bytes)
                .ok_or(Error::Unproved)?;
        }
        if read_line(&mut input).await?.is_some()
            || i64::try_from(total).ok() != Some(header.logical_bytes)
        {
            return Err(Error::Unproved);
        }
        Ok(StagedRecovery {
            generation,
            incarnation: header.incarnation,
            manifest_sha256: manifest.proof.sha256,
            event_head: header.event_head,
            object_count: header.objects,
        })
    }
}

/// The private worker constructs this only after all exact moves have been
/// reconciled. The terminal callback passes it to the 3Hb tombstone writer.
pub struct VerifiedRetirement {
    generation: Uuid,
    intent: serde_json::Value,
}

impl VerifiedRetirement {
    pub fn into_binding(self) -> (Uuid, serde_json::Value) {
        (self.generation, self.intent)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetirementBinding {
    intent_id: Uuid,
    manifest: ManifestLocator,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestLocator {
    object_id: Uuid,
    bucket: String,
    key: String,
    object_revision: i64,
    provider_version: Option<String>,
    size: i64,
    sha256: String,
}

struct RetirementRun<'a> {
    generation: Uuid,
    receipt: String,
    intent: &'a serde_json::Value,
}

impl Captures {
    /// Reconcile the already-admitted intent. Keep the manifest until the
    /// managed bytes and dump are gone. An uncertain effect stays retiring.
    pub async fn retire(
        &self,
        generation: Uuid,
        intent: &serde_json::Value,
    ) -> Result<VerifiedRetirement, Error> {
        tokio::time::timeout(CAPTURE_TIMEOUT, self.retire_inner(generation, intent))
            .await
            .map_err(|_| Error::Unproved)?
    }

    async fn retire_inner(
        &self,
        generation: Uuid,
        intent: &serde_json::Value,
    ) -> Result<VerifiedRetirement, Error> {
        let binding: RetirementBinding =
            serde_json::from_value(intent.clone()).map_err(|_| Error::Unproved)?;
        let row = binding.manifest;
        if row.provider_version.is_some()
            || row.object_revision < 1
            || row.bucket != self.recovery.bucket()
            || row.key != format!("system/backups/{generation}/manifest/{}", row.object_id)
        {
            return Err(Error::Unproved);
        }
        let proof = FileProof {
            bytes: row.size.try_into().map_err(|_| Error::Unproved)?,
            sha256: crate::versions::hash_bytes(&row.sha256).map_err(|_| Error::Unproved)?,
        };
        let source = StoredObject {
            locator: Locator::new(&row.bucket, &row.key)?,
            proof,
        };
        let run = RetirementRun {
            generation,
            receipt: format!("backup-trash:{}", binding.intent_id),
            intent,
        };
        let mut db = exclusive_effect(&self.primary, generation).await?;
        sqlx::query(
            "INSERT INTO checklist.internal_receipts(id,family,revision,subject_id,state,created_at,details)
             SELECT $1,'backup_trash',1,g.id,'pending',clock_timestamp(),jsonb_build_object('next',0)
             FROM checklist.backup_generations g JOIN checklist.objects m ON m.id=g.manifest_object
             WHERE g.id=$2 AND g.state='retiring' AND g.retirement=$3 AND (m.id,m.revision)=($4,$5)
               AND m.object_key=$6 AND m.bucket=$7 AND m.sha256=$8 AND m.size=$9
             ON CONFLICT(id) DO NOTHING",
        ).bind(&run.receipt).bind(generation.to_string()).bind(intent).bind(row.object_id)
            .bind(row.object_revision).bind(&row.key).bind(&row.bucket).bind(proof.sha256.as_slice()).bind(row.size)
            .execute(&mut *db).await?.rows_affected();
        let (completed,next,objects):(bool,i64,Option<i64>)=sqlx::query_as(
            "SELECT r.state='complete',(r.details->>'next')::bigint,
                    COALESCE((r.details->>'object_count')::bigint,g.object_count)
             FROM checklist.internal_receipts r
             JOIN checklist.backup_generations g ON g.id=r.subject_id AND g.state='retiring' AND g.retirement=$3
             WHERE r.id=$1 AND r.subject_id=$2 AND r.family='backup_trash'",
        ).bind(&run.receipt).bind(generation.to_string()).bind(intent).fetch_optional(&mut *db).await?.ok_or(Error::Changed)?;
        if completed {
            return Ok(VerifiedRetirement {
                generation,
                intent: intent.clone(),
            });
        }
        let objects = match objects {
            Some(objects) if next > objects => objects,
            expected => {
                self.retire_payload(&mut db, &run, &source, next, expected)
                    .await?
            }
        };
        if !(0..=MAX_CAPTURE_OBJECTS).contains(&objects) || !(0..=objects + 2).contains(&next) {
            return Err(Error::Unproved);
        }
        if next <= objects + 1 {
            self.retire_part(&mut db, &run, objects + 1, &source, objects)
                .await?;
        }
        self.recovery
            .finish_retirement(generation, &source.locator)
            .await?;
        let changed = sqlx::query(
            "UPDATE checklist.internal_receipts SET state='complete',revision=revision+1
             WHERE id=$1 AND (details->>'next')::bigint=$2 AND NOT details ? 'dispatch'",
        )
        .bind(&run.receipt)
        .bind(objects + 2)
        .execute(&mut *db)
        .await?
        .rows_affected();
        if changed != 1 {
            return Err(Error::Unproved);
        }
        Ok(VerifiedRetirement {
            generation,
            intent: intent.clone(),
        })
    }

    async fn retire_payload(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        manifest: &StoredObject,
        next: i64,
        expected_objects: Option<i64>,
    ) -> Result<i64, Error> {
        let mut file = self.recovery.open_backup_file(&manifest.locator).await?;
        if read_proof(&mut file).await? != manifest.proof {
            return Err(Error::Unproved);
        }
        file.rewind().await.map_err(|_| Error::Unproved)?;
        let mut input = BufReader::new(file);
        let generation = run.generation;
        let header: ManifestHeader =
            serde_json::from_slice(&read_line(&mut input).await?.ok_or(Error::Unproved)?)
                .map_err(|_| Error::Unproved)?;
        if header.generation != generation
            || header.format != "checklist-store-snapshot"
            || header.version != 1
            || !(0..=MAX_CAPTURE_OBJECTS).contains(&header.objects)
            || !(0..=header.objects).contains(&next)
            || expected_objects.is_some_and(|objects| header.objects != objects)
            || !header
                .database
                .locator
                .key()
                .starts_with(&format!("system/backups/{generation}/database/"))
        {
            return Err(Error::Unproved);
        }
        let mut prior = None;
        for ordinal in 0..header.objects {
            let line = read_line(&mut input).await?.ok_or(Error::Unproved)?;
            let part: ManifestObject =
                serde_json::from_slice(&line).map_err(|_| Error::Unproved)?;
            if prior.is_some_and(|id| id >= part.id)
                || part.backup.locator.key()
                    != format!("system/backups/{generation}/managed/{}", part.id)
            {
                return Err(Error::Unproved);
            }
            prior = Some(part.id);
            if ordinal >= next {
                self.retire_part(db, run, ordinal, &part.backup, header.objects)
                    .await?;
            }
        }
        if read_line(&mut input).await?.is_some() {
            return Err(Error::Unproved);
        }
        self.retire_part(db, run, header.objects, &header.database, header.objects)
            .await?;
        Ok(header.objects)
    }

    async fn retire_part(
        &self,
        db: &mut PgConnection,
        run: &RetirementRun<'_>,
        ordinal: i64,
        source: &StoredObject,
        objects: i64,
    ) -> Result<(), Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
        let old:Option<String>=sqlx::query_scalar(
            "SELECT r.details->>'dispatch' FROM checklist.internal_receipts r
             JOIN checklist.backup_generations g ON g.id=r.subject_id
             WHERE r.id=$1 AND (r.details->>'next')::bigint=$2 AND g.state='retiring' AND g.retirement=$3
               AND NOT g.pinned AND g.upgrade_protection IS NULL
               AND NOT EXISTS(SELECT FROM checklist.backup_object_pins p WHERE p.backup_id=g.id AND p.released_at IS NULL)
               AND NOT EXISTS(SELECT FROM checklist.storage_holds h WHERE h.owner_reference_id=g.id
                                                         AND h.kind='restore_backup' AND h.state='active')
             FOR UPDATE OF g,r",
        ).bind(&run.receipt).bind(ordinal).bind(run.intent).fetch_optional(&mut *tx).await?.ok_or(Error::Unproved)?;
        if let Some(key) = old {
            if key != source.locator.key() {
                return Err(Error::Unproved);
            }
        } else {
            sqlx::query("UPDATE checklist.internal_receipts SET details=details||jsonb_build_object('dispatch',$2::text)
                         WHERE id=$1")
                .bind(&run.receipt).bind(source.locator.key()).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        if !self.recovery.absent(&source.locator).await? {
            self.recovery.verify(source).await?;
        }
        self.recovery.remove(&source.locator).await?;
        if !self.recovery.absent(&source.locator).await? {
            return Err(Error::Unproved);
        }
        // Keep the validated count with progress so replay can finish after the manifest is gone.
        sqlx::query(
            "UPDATE checklist.internal_receipts SET revision=revision+1,
             details=jsonb_build_object('next',$2::bigint,'object_count',$4::bigint)
             WHERE id=$1 AND details->>'dispatch'=$3",
        )
        .bind(&run.receipt)
        .bind(ordinal + 1)
        .bind(source.locator.key())
        .bind(objects)
        .execute(db)
        .await?;
        Ok(())
    }
}
