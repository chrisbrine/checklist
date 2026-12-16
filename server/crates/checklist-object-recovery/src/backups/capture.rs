use super::{Error, ExactStorage, FileProof, StoredObject};
use crate::backend::Locator;
use crate::cleanup::{exclusive_effect, lock, primary};
use checklist_object_operations::backups::evict_page_cache;
use sqlx::pool::PoolConnection;
use sqlx::postgres::PgAdvisoryLockGuard;
use sqlx::{Connection, PgConnection, PgPool, Postgres, types::Json};
use std::path::{Path, PathBuf};
use std::{sync::Arc, time::Duration};
use tokio::io::BufReader;
use tokio::sync::{Mutex, OwnedMutexGuard};
use tokio::time::{Instant, timeout_at};
use uuid::Uuid;

mod managed;
mod manifest;
mod publication;
mod retirement;
mod snapshot;
mod spool;
mod staging;

use manifest::{ManifestHeader, ManifestWriter, verify_manifest_file};
use publication::{RecoveryFile, reserve_manifest};
pub use retirement::VerifiedRetirement;
use snapshot::CaptureMetadata;
pub use snapshot::{PgDump, SnapshotWriter};
pub(super) use spool::create_private;
use spool::{attempt_path, complete_file, open_private, path_exists, retire_spool};
pub use staging::StagedRecovery;

const PAGE: i64 = 256;
pub(super) const MANIFEST_BUFFER_BYTES: usize = 64 * 1024;
const MAX_CAPTURE_OBJECTS: i64 = 500_000;
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(1800);
// The copy and verification pass does per-body work on the recovery store.
const CAPTURE_PER_BODY: Duration = Duration::from_millis(100);
type Res<T> = Result<T, Error>;
fn unproved<E>(_: E) -> Error {
    Error::Unproved
}
struct CaptureLease {
    db: Mutex<PgAdvisoryLockGuard<PoolConnection<Postgres>>>,
    _local: OwnedMutexGuard<()>,
}
type CaptureEffect = Arc<CaptureLease>;

fn materialization_timeout(objects: i64) -> Res<Duration> {
    let count = u32::try_from(objects).map_err(unproved)?;
    if objects > MAX_CAPTURE_OBJECTS {
        return Err(Error::CaptureObjectCapacity);
    }
    Ok(CAPTURE_TIMEOUT + CAPTURE_PER_BODY * count)
}

/// Captures use a private backup root and an operator-owned scratch directory.
/// This worker has no signing or client route.
pub struct Captures {
    primary: PgPool,
    incarnation: Uuid,
    managed: ExactStorage,
    recovery: ExactStorage,
    materializing: Arc<Mutex<()>>,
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
            materializing: Arc::new(Mutex::new(())),
        })
    }

    /// Commit the coarse fence first. Previously admitted effects stay
    /// eligible for exact reconciliation. They must drain before snapshot.
    pub async fn begin(&self, operation: Uuid) -> Res<()> {
        let (id, mut tx) = (operation.to_string(), self.primary.begin().await?);
        primary(&mut tx, self.incarnation).await?;
        lock(&mut tx).await?;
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
        for sql in [
            "INSERT INTO checklist.backup_generations(id,revision,state,created_at)
             VALUES($1,1,'capturing',clock_timestamp()) ON CONFLICT(id) DO NOTHING",
            "INSERT INTO checklist.backup_capture_barriers(backup_id,state) VALUES($1,'draining')
             ON CONFLICT(backup_id) DO NOTHING",
        ] {
            sqlx::query(sql).bind(&id).execute(&mut *tx).await?;
        }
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
    ) -> Res<VerifiedCapture> {
        let started = Instant::now();
        let (effect, metadata) = timeout_at(started + CAPTURE_TIMEOUT, async {
            let local = self.materializing.clone().lock_owned().await;
            let db = Mutex::new(exclusive_effect(&self.primary, operation).await?);
            let effect = Arc::new(CaptureLease { db, _local: local });
            let metadata = {
                let mut db = effect.db.lock().await;
                self.capture_database(&mut db, operation, files.database, writer)
                    .await?
            };
            Ok::<_, Error>((effect, metadata))
        })
        .await
        .map_err(|_| Error::CaptureDeadline)??;
        let deadline = started + materialization_timeout(metadata.objects)?;
        let result = timeout_at(
            deadline,
            self.publish_capture(&effect, operation, files.manifest, metadata),
        )
        .await
        .map_err(|_| Error::CaptureDeadline);
        if let Ok(lease) = Arc::try_unwrap(effect) {
            let _ = lease.db.into_inner().release_now().await;
        }
        result?
    }
    async fn publish_capture(
        &self,
        effect: &CaptureEffect,
        operation: Uuid,
        manifest: &Path,
        metadata: CaptureMetadata,
    ) -> Res<VerifiedCapture> {
        let (mut db, id) = (effect.db.lock().await, operation.to_string());
        let (staged, proof) = self
            .write_manifest(&mut db, operation, manifest, &metadata, effect)
            .await?;
        let obj =
            reserve_manifest(&mut db, self.incarnation, &self.recovery, operation, proof).await?;
        complete_file(&staged, manifest).await?;
        let locator = self
            .recovery
            .locator(&format!("system/backups/{operation}/manifest/{obj}"))?;
        let file = StoredObject { locator, proof };
        self.publish_file(&mut db, &id, RecoveryFile::Manifest(obj), manifest, &file)
            .await?;
        Ok(VerifiedCapture {
            manifest_object: obj,
            manifest_sha256: proof.sha256,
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
    ) -> Res<CaptureMetadata> {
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
        effect: &CaptureEffect,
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
        let mut manifest = ManifestWriter::new(self.recovery.spool_writer(&mut encrypted).await?);
        manifest.write_line(&header).await?;
        self.copy_managed_objects(db, operation, metadata.objects, &mut manifest, effect)
            .await?;
        manifest.shutdown().await?;
        encrypted.sync_all().await.map_err(unproved)?;
        evict_page_cache(&encrypted);
        drop(encrypted);
        let r = BufReader::with_capacity(MANIFEST_BUFFER_BYTES, self.open_spool(&staged).await?);
        Ok((staged, verify_manifest_file(db, r, &header).await?))
    }
    async fn open_spool(&self, path: &Path) -> Res<impl tokio::io::AsyncRead + Unpin + use<>> {
        self.recovery.spool_reader(open_private(path).await?).await
    }
    /// An explicit service abort after the original I/O has stopped. Aborted
    /// private parts stay quarantined for exact-locator retirement.
    pub async fn abort(&self, operation: Uuid) -> Res<()> {
        let _local = self.materializing.lock().await;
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
        for sql in [
            "UPDATE checklist.backup_capture_locators SET released_at=clock_timestamp()
             WHERE backup_id=$1::checklist.entity_id AND released_at IS NULL",
            "UPDATE checklist.backup_generations SET state='incomplete',revision=revision+1
             WHERE id=$1 AND state='capturing'",
        ] {
            sqlx::query(sql).bind(&id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }
}

#[cfg(test)]
mod timeout_tests {
    use super::*;

    #[test]
    fn materialization_budget_preserves_base_and_scales_with_captured_count() {
        assert_eq!(materialization_timeout(0).unwrap(), CAPTURE_TIMEOUT);
        assert_eq!(
            materialization_timeout(245_839).unwrap(),
            Duration::from_millis(26_383_900)
        );
        assert_eq!(
            materialization_timeout(MAX_CAPTURE_OBJECTS).unwrap(),
            Duration::from_secs(51_800)
        );
    }

    #[test]
    fn materialization_budget_refuses_invalid_counts() {
        assert!(materialization_timeout(-1).is_err());
        assert!(materialization_timeout(MAX_CAPTURE_OBJECTS + 1).is_err());
        assert!(materialization_timeout(i64::MAX).is_err());
    }
}
