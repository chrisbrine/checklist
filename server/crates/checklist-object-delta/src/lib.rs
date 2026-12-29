//! CL-697 seal-object-delta: seal the live managed objects that a verified
//! backup generation and earlier deltas do not already cover.
//!
//! A protected upgrade binds every live object without a full capture: the
//! base generation G plus delta D1 (sealed while Checklist serves) plus delta D2
//! (inside the fence, after writers stop) cover the live inventory. Each delta
//! writes sealed copies to `system/backups/<delta>/managed/<object>` and a sealed
//! manifest to `system/backups/<delta>/manifest/<delta>`. It reads the store and
//! never writes to it, so it needs no schema change and no capture barrier.
pub mod incremental;
mod manifest;
mod operator;
pub mod portable;
pub mod verified_reader;

pub use operator::{parse_request, run};

use checklist_object_operations::{
    StorageError as Error,
    backend::Locator,
    backups::{ExactStorage, FileProof, StoredObject},
};
use manifest::{ManifestObject, prior_cover, write_manifest};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::{collections::HashMap, sync::Arc, time::Instant};
use uuid::Uuid;

pub(crate) type Res<T> = Result<T, Error>;

pub(crate) fn unproved<E>(_: E) -> Error {
    Error::Unproved
}

/// The base generation and the earlier deltas (with their manifest SHA-256) it extends.
pub struct DeltaRequest {
    pub base: Uuid,
    pub prior: Vec<(Uuid, [u8; 32])>,
}

#[derive(sqlx::FromRow)]
struct LiveObject {
    id: Uuid,
    bucket: String,
    key: Option<String>,
    size: i64,
    sha256: Vec<u8>,
    unsupported: bool,
}

impl LiveObject {
    fn proof(&self) -> Res<FileProof> {
        Ok(FileProof {
            bytes: self.size.try_into().map_err(unproved)?,
            sha256: self.sha256.as_slice().try_into().map_err(unproved)?,
        })
    }

    fn sealed_as(&self, recovery: &ExactStorage, delta: Uuid) -> Res<ManifestObject> {
        if self.unsupported {
            return Err(Error::Unproved);
        }
        let key = self.key.as_deref().ok_or(Error::Unproved)?;
        let proof = self.proof()?;
        let backup = recovery.locator(&format!("system/backups/{delta}/managed/{}", self.id))?;
        Ok(ManifestObject {
            id: self.id,
            source: Locator::new(&self.bucket, key)?,
            backup: StoredObject {
                locator: backup,
                proof,
            },
        })
    }
}

/// Seal every live managed object that `request` does not cover; returns the receipt.
pub async fn seal_object_delta(
    db: &PgPool,
    managed: &ExactStorage,
    recovery: &ExactStorage,
    request: &DeltaRequest,
) -> Res<Value> {
    let started = Instant::now();
    let covered = prior_cover(recovery, request).await?;
    let mut uncovered = read_uncovered(db, request.base, managed.bucket()).await?;
    if uncovered.iter().any(|object| object.unsupported) {
        return Err(Error::Unproved);
    }
    uncovered.sort_unstable_by_key(|object| object.id);
    let delta = Uuid::new_v4();
    let sealed = uncovered
        .iter()
        .filter(|object| !is_covered(&covered, object))
        .map(|object| object.sealed_as(recovery, delta))
        .collect::<Res<Vec<_>>>()?;
    seal_batch(managed, recovery, &sealed).await?;
    let manifest = write_manifest(recovery, delta, request, &sealed).await?;
    Ok(receipt(delta, request, &sealed, &manifest, started))
}

async fn read_uncovered(db: &PgPool, base: Uuid, managed_bucket: &str) -> Res<Vec<LiveObject>> {
    let mut tx = db
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ")
        .await?;
    sqlx::query("SET TRANSACTION READ ONLY")
        .execute(&mut *tx)
        .await?;
    require_verified_base(&mut tx, base).await?;
    let rows = uncovered(&mut tx, base, managed_bucket).await?;
    tx.commit().await?;
    Ok(rows)
}

async fn require_verified_base(db: &mut PgConnection, base: Uuid) -> Res<()> {
    let verified: bool = sqlx::query_scalar(
        "SELECT NOT pg_is_in_recovery() AND EXISTS(
             SELECT 1 FROM checklist.backup_generations
             WHERE id = $1 AND state = 'complete' AND verified_at IS NOT NULL
               AND cleanup_proof_order IS NOT NULL AND manifest_object IS NOT NULL
         )",
    )
    .bind(base.to_string())
    .fetch_one(db)
    .await?;
    verified.then_some(()).ok_or(Error::Missing)
}

/// Live managed objects that the base generation does not hold with the same proof,
/// plus any managed row carrying unsupported provider versions or bucket mismatches.
async fn uncovered(
    db: &mut PgConnection,
    base: Uuid,
    managed_bucket: &str,
) -> Res<Vec<LiveObject>> {
    Ok(sqlx::query_as(
        "SELECT o.id, o.bucket,
                CASE WHEN o.state = 'trashed' THEN o.trash_key ELSE o.object_key END AS key,
                o.size::bigint AS size, o.sha256::bytea AS sha256,
                (o.bucket <> $2
                 OR o.provider_version IS NOT NULL
                 OR (o.state = 'trashed'
                     AND (o.trash_key IS NULL OR o.trash_provider_version IS NOT NULL)))
                  AS unsupported
         FROM checklist.objects o
         JOIN checklist.backup_generations g ON g.id = $1
         LEFT JOIN checklist.backup_objects b
           ON b.backup_id = $1 AND b.object_id = o.id
          AND b.sha256 = o.sha256 AND b.size = o.size
          AND b.provider_version IS NULL
         LEFT JOIN checklist.backup_sealed_objects s
           ON g.storage_format = 'incremental_v2'
          AND s.object_id = o.id AND s.sha256 = o.sha256 AND s.size = o.size
          AND s.retiring_by_backup_id IS NULL
          AND s.first_proof_order IS NOT NULL
          AND s.first_proof_order <= g.cleanup_proof_order
          AND (s.removed_before_proof_order IS NULL
               OR s.removed_before_proof_order > g.cleanup_proof_order)
         WHERE o.bucket_role = 'managed' AND o.state IN ('available', 'trashed')
           AND ((b.object_id IS NULL AND s.object_id IS NULL)
                OR o.bucket <> $2
                OR o.provider_version IS NOT NULL
                OR (o.state = 'trashed'
                    AND (o.trash_key IS NULL OR o.trash_provider_version IS NOT NULL)))",
    )
    .bind(base.to_string())
    .bind(managed_bucket)
    .fetch_all(db)
    .await?)
}

fn is_covered(covered: &HashMap<Uuid, FileProof>, object: &LiveObject) -> bool {
    covered.get(&object.id).is_some_and(|proof| {
        u64::try_from(object.size).is_ok_and(|size| size == proof.bytes)
            && proof.sha256.as_slice() == object.sha256.as_slice()
    })
}

async fn seal_batch(
    managed: &ExactStorage,
    recovery: &ExactStorage,
    objects: &[ManifestObject],
) -> Res<()> {
    for group in objects.chunks(ExactStorage::MANAGED_COPY_BATCH) {
        let copies: Vec<_> = group
            .iter()
            .map(|object| {
                let source = StoredObject {
                    locator: object.source.clone(),
                    proof: object.backup.proof,
                };
                (source, object.backup.clone())
            })
            .collect();
        managed
            .copy_managed_backup_batch(recovery, &copies, Arc::new(()))
            .await?;
    }
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn receipt(
    delta: Uuid,
    request: &DeltaRequest,
    sealed: &[ManifestObject],
    (manifest, proof): &(Locator, FileProof),
    started: Instant,
) -> Value {
    let objects: Vec<Value> = sealed
        .iter()
        .map(|o| {
            json!({"id": o.id, "key": o.backup.locator.key(), "bytes": o.backup.proof.bytes,
                        "sha256": hex(&o.backup.proof.sha256)})
        })
        .collect();
    json!({
        "format": "checklist-object-delta-receipt/1", "delta": delta, "base_generation": request.base,
        "prior": request.prior.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        "objects": sealed.len(), "logical_bytes": sealed.iter().map(|o| o.backup.proof.bytes).sum::<u64>(),
        "manifest": {"key": manifest.key(), "bytes": proof.bytes, "sha256": hex(&proof.sha256)},
        "sealed": objects, "seconds": started.elapsed().as_secs_f64(),
    })
}

#[cfg(test)]
mod tests;
