use super::{
    CaptureEffect, Captures, Error, ExactStorage, FileProof, Res, StoredObject, VerifiedCapture,
    complete_file, primary, snapshot::reserve_recovery, unproved,
};
use checklist_object_delta::incremental::{
    CaptureMetadata, PhaseTimingsMs, stage_publish_proof_order,
};
use sqlx::{Connection, PgConnection};
use std::path::Path;
use tokio::time::Instant;
use uuid::Uuid;

pub(super) enum RecoveryFile {
    Database(Uuid),
    Manifest(Uuid),
}
impl Captures {
    pub(super) async fn publish_capture(
        &self,
        effect: &CaptureEffect,
        operation: Uuid,
        manifest: &Path,
        metadata: CaptureMetadata,
        (started, freeze_ms): (Instant, u64),
    ) -> Res<VerifiedCapture> {
        let (mut db, id) = (effect.lock_db().await?, operation.to_string());
        let ((staged, proof, inv_digest), seal, (object_seal_ms, manifest_ms)) =
            Box::pin(self.write_manifest(&mut db, operation, manifest, &metadata, effect)).await?;
        let t_pub = Instant::now();
        let obj =
            reserve_manifest(&mut db, self.incarnation, &self.recovery, operation, proof).await?;
        complete_file(&staged, manifest).await?;
        let locator = self
            .recovery
            .locator(&format!("system/backups/{operation}/manifest/{obj}"))?;
        let file = StoredObject { locator, proof };
        Box::pin(self.publish_file(&mut db, &id, RecoveryFile::Manifest(obj), manifest, &file))
            .await?;
        if metadata.is_incremental() {
            stage_publish_proof_order(&mut db, self.incarnation, &id).await?;
        }
        let publish_ms = t_pub.elapsed().as_millis() as u64;
        let telemetry = metadata.telemetry(
            &seal,
            inv_digest,
            PhaseTimingsMs {
                begin_ms: 0,
                freeze_ms,
                wal_seal_ms: metadata.wal_seal_ms,
                object_seal_ms,
                manifest_ms,
                publish_ms,
                total_ms: started.elapsed().as_millis() as u64,
            },
        );
        Ok(VerifiedCapture {
            manifest_object: obj,
            manifest_sha256: proof.sha256,
            object_count: metadata.objects,
            logical_bytes: metadata.logical_bytes,
            captured_project_ids: metadata.projects,
            object_manifest_digest: inv_digest,
            telemetry,
        })
    }

    pub(super) async fn publish_file(
        &self,
        db: &mut PgConnection,
        id: &str,
        file: RecoveryFile,
        path: &Path,
        object: &StoredObject,
    ) -> Res<()> {
        let part = self.admit_file(db, id, file, object).await?;
        if self.recovery.absent(&object.locator).await? {
            self.recovery
                .publish_encrypted_spool(&object.locator, path, object.proof)
                .await?;
        } else {
            self.recovery.verify(object).await?;
        }
        let size = i64::try_from(object.proof.bytes).map_err(unproved)?;
        let changed = sqlx::query(include_str!("publish_available.sql"))
            .bind(part)
            .bind(object.locator.bucket())
            .bind(object.locator.key())
            .bind(object.proof.sha256.as_slice())
            .bind(size)
            .execute(db)
            .await?
            .rows_affected();
        (changed == 1).then_some(()).ok_or(Error::Unproved)
    }
    async fn admit_file(
        &self,
        db: &mut PgConnection,
        id: &str,
        file: RecoveryFile,
        object: &StoredObject,
    ) -> Res<Uuid> {
        let mut tx = db.begin().await?;
        primary(&mut tx, self.incarnation).await?;
        let (part, query) = match file {
            RecoveryFile::Database(part) => (
                part,
                "UPDATE checklist.backup_capture_barriers
                 SET database_dispatch_at=coalesce(database_dispatch_at,clock_timestamp())
                 WHERE backup_id=$1 AND state='capturing' AND database_part=$2",
            ),
            RecoveryFile::Manifest(part) => (
                part,
                "UPDATE checklist.backup_capture_barriers
                 SET manifest_dispatch_at=coalesce(manifest_dispatch_at,clock_timestamp())
                 WHERE backup_id=$1 AND state='capturing' AND manifest_part=$2",
            ),
        };
        let size = i64::try_from(object.proof.bytes).map_err(unproved)?;
        let exact: bool = sqlx::query_scalar(include_str!("admit_exact.sql"))
            .bind(part)
            .bind(object.locator.bucket())
            .bind(object.locator.key())
            .bind(object.proof.sha256.as_slice())
            .bind(size)
            .fetch_one(&mut *tx)
            .await?;
        exact.then_some(()).ok_or(Error::Unproved)?;
        let recorded = sqlx::query(query)
            .bind(id)
            .bind(part)
            .execute(&mut *tx)
            .await?
            .rows_affected();
        (recorded == 1).then_some(()).ok_or(Error::Changed)?;
        tx.commit().await?;
        Ok(part)
    }
}
pub(super) async fn reserve_manifest(
    db: &mut PgConnection,
    incarnation: Uuid,
    storage: &ExactStorage,
    generation: Uuid,
    proof: FileProof,
) -> Res<Uuid> {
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
    let part =
        if let Some(part) = part {
            let size = i64::try_from(proof.bytes).map_err(unproved)?;
            let exact: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.objects WHERE id=$1 AND sha256=$2 AND size=$3)",
        ).bind(part).bind(proof.sha256.as_slice()).bind(size).fetch_one(&mut *tx).await?;
            exact.then_some(()).ok_or(Error::Unproved)?;
            part
        } else {
            let part = Uuid::new_v4();
            let locator =
                storage.locator(&format!("system/backups/{generation}/manifest/{part}"))?;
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
