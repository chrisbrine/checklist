use super::{Error, ExactStorage, FileProof, StoredObject};
use crate::{
    backend::Locator,
    cleanup::{exclusive_effect, lock, primary},
};
use sqlx::{Connection, PgConnection, PgPool, types::Json};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::io::{AsyncWriteExt, BufReader};
use uuid::Uuid;

mod manifest;
mod publication;
mod retirement;
mod snapshot;
mod spool;
mod staging;

pub use retirement::VerifiedRetirement;
pub use snapshot::{PgDump, SnapshotWriter};
pub(super) use spool::create_private;
pub use staging::StagedRecovery;

use manifest::{ManifestHeader, ManifestObject, verify_manifest_file, write_line};
use publication::{RecoveryFile, reserve_manifest};
use snapshot::CaptureMetadata;
use spool::{attempt_path, complete_file, open_private, path_exists, retire_spool};

const PAGE: i64 = 128;
const MAX_CAPTURE_OBJECTS: i64 = 500_000;
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(1800);

#[derive(sqlx::FromRow)]
struct Captured {
    object_id: Uuid,
    locator: Json<Locator>,
    size: i64,
    sha256: Vec<u8>,
    dispatch_at: Option<time::OffsetDateTime>,
    copied: bool,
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

/// Captures use a private backup root and an operator-owned scratch directory.
/// This worker has no signing or client route.
pub struct Captures {
    primary: PgPool,
    incarnation: Uuid,
    managed: ExactStorage,
    recovery: ExactStorage,
}

#[derive(Clone, Copy)]
pub struct CaptureFiles<'a> {
    pub database: &'a Path,
    pub manifest: &'a Path,
}

impl CaptureFiles<'_> {
    /// Only capture-owned filenames in the worker's private generation directory.
    /// A previous release used plaintext in these same locations.
    pub async fn retire(&self) -> Result<(), Error> {
        retire_spool(self.database).await?;
        retire_spool(self.manifest).await
    }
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
        let metadata = self
            .capture_database(&mut db, operation, files.database, writer)
            .await?;

        let (staged, manifest_proof) = self
            .write_manifest(&mut db, operation, files.manifest, &metadata)
            .await?;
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
            RecoveryFile::Manifest(manifest_object),
            files.manifest,
            &StoredObject {
                locator: manifest_locator,
                proof: manifest_proof,
            },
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

    async fn capture_database(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        path: &Path,
        writer: &impl SnapshotWriter,
    ) -> Result<CaptureMetadata, Error> {
        let id = operation.to_string();
        let state: String = sqlx::query_scalar(
            "SELECT state FROM checklist.backup_capture_barriers WHERE backup_id=$1",
        )
        .bind(&id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Missing)?;
        if state == "draining" {
            self.freeze(db, operation, path, writer).await?;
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
        if self.recovery.absent(&metadata.database.locator).await? {
            let staged = attempt_path(path, database_id)?;
            if path_exists(&staged).await? {
                complete_file(&staged, path).await?;
            }
        }
        self.publish_file(
            db,
            &id,
            RecoveryFile::Database(database_id),
            path,
            &metadata.database,
        )
        .await?;
        Ok(metadata)
    }

    async fn write_manifest(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        path: &Path,
        metadata: &CaptureMetadata,
    ) -> Result<(PathBuf, FileProof), Error> {
        let header = ManifestHeader {
            format: "checklist-store-snapshot".into(),
            version: 1,
            generation: operation,
            incarnation: metadata.incarnation,
            event_head: metadata.event_head,
            objects: metadata.objects,
            logical_bytes: metadata.logical_bytes,
            database: metadata.database.clone(),
        };
        retire_spool(path).await?;
        let staged = attempt_path(path, operation)?;
        let mut encrypted = create_private(&staged).await?;
        let mut manifest = self.recovery.spool_writer(&mut encrypted).await?;
        write_line(&mut manifest, &header).await?;
        self.copy_managed_objects(db, operation, metadata.objects, &mut manifest)
            .await?;
        manifest.shutdown().await.map_err(|_| Error::Unproved)?;
        drop(manifest);
        encrypted.sync_all().await.map_err(|_| Error::Unproved)?;
        drop(encrypted);
        let manifest_proof =
            verify_manifest_file(db, BufReader::new(self.open_spool(&staged).await?), &header)
                .await?;
        Ok((staged, manifest_proof))
    }

    async fn copy_managed_objects(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        objects: i64,
        manifest: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> Result<(), Error> {
        let id = operation.to_string();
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
                let item = self.copy_managed_entry(db, operation, &id, &entry).await?;
                write_line(manifest, &item).await?;
                after = Some(entry.object_id);
                observed += 1;
            }
        }
        if observed != objects {
            return Err(Error::Unproved);
        }
        Ok(())
    }

    async fn copy_managed_entry(
        &self,
        db: &mut PgConnection,
        operation: Uuid,
        id: &str,
        entry: &Captured,
    ) -> Result<ManifestObject, Error> {
        let source = entry.source()?;
        let target = StoredObject {
            locator: self.recovery.locator(&format!(
                "system/backups/{operation}/managed/{}",
                entry.object_id
            ))?,
            proof: source.proof,
        };
        if entry.dispatch_at.is_none() {
            self.dispatch_managed_entry(db, id, entry.object_id).await?;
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
            ).bind(id).bind(entry.object_id).bind(target.locator.key()).execute(&mut *db).await?;
        }
        Ok(ManifestObject {
            id: entry.object_id,
            source: source.locator,
            backup: target,
        })
    }

    async fn dispatch_managed_entry(
        &self,
        db: &mut PgConnection,
        id: &str,
        object_id: Uuid,
    ) -> Result<(), Error> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let changed=sqlx::query(
            "UPDATE checklist.backup_capture_locators SET dispatch_at=clock_timestamp()
                         WHERE backup_id=$1 AND object_id=$2 AND released_at IS NULL AND dispatch_at IS NULL",
        ).bind(id).bind(object_id).execute(&mut *tx).await?.rows_affected();
        if changed != 1 {
            return Err(Error::Changed);
        }
        tx.commit().await?;
        Ok(())
    }

    async fn open_spool(
        &self,
        path: &Path,
    ) -> Result<impl tokio::io::AsyncRead + Unpin + use<>, Error> {
        self.recovery.spool_reader(open_private(path).await?).await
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
