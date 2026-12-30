use super::{Error, ExactStorage, FileProof, StoredObject};
use crate::{
    backend::Locator,
    cleanup::{exclusive_effect, lock, primary},
};
use checklist_object_delta::incremental::{
    CaptureMetadata, CaptureTelemetry, MANIFEST_BUFFER_BYTES, PresealCursor, WalSnapshotConfig,
    clear_staged_proof_order,
};
use sqlx::{Connection, PgConnection, PgPool, types::Json};
use std::{path::Path, sync::Arc, time::Duration};
use tokio::{sync::Mutex, time::Instant};
use uuid::Uuid;

mod lease;
mod managed;
mod manifest;
mod publication;
mod retirement;
mod snapshot;
mod spool;
mod staging;
mod wal_snapshot;

use lease::{
    CaptureEffect, CaptureLease, ExplicitEffect, acquire_effect_within,
    materialization_timeout_from, release_capture, release_effect, within,
};
use publication::RecoveryFile;
pub use retirement::VerifiedRetirement;
pub use snapshot::{PgDump, SnapshotWriter};
pub(super) use spool::create_private;
use spool::{attempt_path, complete_file, path_exists, retire_spool};
pub use staging::StagedRecovery;

const MAX_CAPTURE_OBJECTS: i64 = 500_000;
pub const CAPTURE_TIMEOUT: Duration = Duration::from_secs(1800);
// The copy and verification pass does per-body work on the recovery store.
const CAPTURE_PER_BODY: Duration = Duration::from_millis(100);
type Res<T> = Result<T, Error>;
fn unproved<E>(_: E) -> Error {
    Error::Unproved
}

/// Captures use a private backup root and an operator-owned scratch directory.
/// This worker has no signing or client route.
pub struct Captures {
    primary: PgPool,
    incarnation: Uuid,
    managed: ExactStorage,
    recovery: ExactStorage,
    wal_config: Option<WalSnapshotConfig>,
    materializing: Arc<Mutex<PresealCursor>>,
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
    pub object_manifest_digest: [u8; 32],
    pub telemetry: CaptureTelemetry,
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
            wal_config: None,
            materializing: Arc::default(),
        })
    }

    pub fn with_wal_config(mut self, config: WalSnapshotConfig) -> Self {
        self.wal_config = Some(config);
        self
    }

    pub async fn has_retiring_incremental(&self) -> Res<bool> {
        checklist_object_delta::incremental::has_retiring_incremental(&self.primary).await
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
        if checklist_object_delta::incremental::has_conflicting_activity(&mut tx, &id).await? {
            return Err(Error::Busy);
        }
        for sql in [
            "INSERT INTO checklist.backup_generations(id,revision,state,storage_format,created_at)
             VALUES($1,1,'capturing','incremental_v2',clock_timestamp()) ON CONFLICT(id) DO NOTHING",
            "INSERT INTO checklist.backup_capture_barriers(backup_id,state) VALUES($1,'draining')
             ON CONFLICT(backup_id) DO NOTHING",
        ] {
            sqlx::query(sql).bind(&id).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// A draining generation can retry the snapshot with a fresh private file.
    /// A capturing generation can only resume the original committed snapshot.
    pub async fn materialize(
        &self,
        operation: Uuid,
        files: CaptureFiles<'_>,
        writer: &impl SnapshotWriter,
    ) -> Res<VerifiedCapture> {
        self.materialize_within(operation, files, writer, CAPTURE_TIMEOUT)
            .await
    }

    pub(super) async fn materialize_within(
        &self,
        operation: Uuid,
        files: CaptureFiles<'_>,
        writer: &impl SnapshotWriter,
        budget: Duration,
    ) -> Res<VerifiedCapture> {
        let started = Instant::now();
        let initial = started + budget;
        let local = within(
            initial,
            Box::pin(async { Ok(self.materializing.clone().lock_owned().await) }),
        )
        .await?;
        let guard =
            acquire_effect_within(&self.primary, operation, initial, Error::CaptureDeadline)
                .await?;
        let effect = CaptureLease::new(guard, local);
        let result = Box::pin(self.run_capture(
            &effect,
            operation,
            files,
            writer,
            (started, budget),
        ))
        .await;
        release_capture(effect).await;
        result
    }

    async fn run_capture(
        &self,
        effect: &CaptureEffect,
        operation: Uuid,
        files: CaptureFiles<'_>,
        writer: &impl SnapshotWriter,
        (started, budget): (Instant, Duration),
    ) -> Res<VerifiedCapture> {
        let cap_fut = Box::pin(async {
            let (t0, mut db) = (Instant::now(), effect.lock_db().await?);
            let fut = self.capture_database(&mut db, operation, files.database, writer);
            Ok((Box::pin(fut).await?, t0.elapsed().as_millis() as u64))
        });
        let (metadata, freeze_ms) = within(started + budget, cap_fut).await?;
        let deadline = started + materialization_timeout_from(budget, metadata.objects)?;
        let args = (started, freeze_ms);
        let pub_fut = self.publish_capture(effect, operation, files.manifest, metadata, args);
        within(deadline, Box::pin(pub_fut)).await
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
            Box::pin(self.freeze(db, operation, path, writer)).await?;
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
            complete_staged_if_present(&staged, path).await?;
        }
        let file = RecoveryFile::Database(database_id);
        Box::pin(self.publish_file(db, &id, file, path, &metadata.database)).await?;
        Ok(metadata)
    }

    /// An explicit service abort after the original I/O has stopped. Aborted
    /// private parts stay quarantined for exact-locator retirement.
    pub async fn abort(&self, operation: Uuid) -> Res<()> {
        let _local = self.materializing.lock().await;
        let mut db = exclusive_effect(&self.primary, operation).await?;
        let result = async {
            let id = operation.to_string();
            clear_staged_proof_order(&mut db, self.incarnation, &id).await?;
            let mut tx = db.begin().await?;
            primary(&mut tx, self.incarnation).await?;
            lock(&mut tx).await?;
            let changed = sqlx::query(
                "UPDATE checklist.backup_capture_barriers SET state='aborted'
                 WHERE backup_id=$1 AND state IN ('draining','capturing')",
            )
            .bind(&id)
            .execute(&mut *tx)
            .await?
            .rows_affected();
            (changed == 1).then_some(()).ok_or(Error::Changed)?;
            sqlx::query(
                "UPDATE checklist.backup_capture_locators SET released_at=clock_timestamp()
                 WHERE backup_id=$1::checklist.entity_id AND released_at IS NULL",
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
        .await;
        release_effect(db).await;
        result
    }
}

async fn complete_staged_if_present(staged: &Path, path: &Path) -> Res<()> {
    if path_exists(staged).await? {
        complete_file(staged, path).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "capture/callsite_fixture.rs"]
mod callsite_fixture;
#[cfg(test)]
#[path = "capture/callsite_schema.rs"]
mod callsite_schema;
#[cfg(test)]
#[path = "capture/callsite_tests.rs"]
mod callsite_tests;
#[cfg(test)]
#[path = "capture/lease_tests.rs"]
mod lease_tests;
