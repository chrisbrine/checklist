//! CL-697 seal-object-delta: seal the live managed objects that a verified
//! backup generation and earlier deltas do not already cover.
//!
//! A protected upgrade binds every live object without a full capture: the
//! base generation G plus delta D1 (sealed while Checklist serves) plus delta D2
//! (inside the fence, after writers stop) cover the live inventory. Each delta
//! writes sealed copies to `system/backups/<delta>/managed/<object>` and a sealed
//! manifest to `system/backups/<delta>/manifest/<delta>`. It reads the store and
//! never writes to it, so it needs no schema change and no capture barrier.
mod operator;

pub use operator::{parse_request, run};

use checklist_object_operations::{
    StorageError as Error,
    backend::Locator,
    backups::{ExactStorage, FileProof, StoredObject},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::{collections::HashMap, sync::Arc, time::Instant};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

type Res<T> = Result<T, Error>;

fn unproved<E>(_: E) -> Error {
    Error::Unproved
}

const DELTA_FORMAT: &str = "checklist-object-delta";
const MAX_DELTA_MANIFEST: u64 = 64 * 1024 * 1024;

/// The base generation and the earlier deltas (with their manifest SHA-256) it extends.
pub struct DeltaRequest {
    pub base: Uuid,
    pub prior: Vec<(Uuid, [u8; 32])>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeltaHeader {
    format: String,
    version: u32,
    delta: Uuid,
    base_generation: Uuid,
    prior: Vec<Uuid>,
    objects: u64,
    logical_bytes: u64,
}

/// One sealed copy; the same row shape as a generation manifest's managed rows.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ManifestObject {
    id: Uuid,
    source: Locator,
    backup: StoredObject,
}

#[derive(sqlx::FromRow)]
struct LiveObject {
    id: Uuid,
    bucket: String,
    key: String,
    size: i64,
    sha256: Vec<u8>,
}

impl LiveObject {
    fn proof(&self) -> Res<FileProof> {
        Ok(FileProof {
            bytes: self.size.try_into().map_err(unproved)?,
            sha256: self.sha256.as_slice().try_into().map_err(unproved)?,
        })
    }

    fn sealed_as(&self, recovery: &ExactStorage, delta: Uuid) -> Res<ManifestObject> {
        let proof = self.proof()?;
        let backup = recovery.locator(&format!("system/backups/{delta}/managed/{}", self.id))?;
        Ok(ManifestObject {
            id: self.id,
            source: Locator::new(&self.bucket, &self.key)?,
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
    require_verified_base(db, request.base).await?;
    let covered = prior_cover(recovery, request).await?;
    let delta = Uuid::new_v4();
    let mut uncovered = uncovered(db, request.base).await?;
    uncovered.sort_unstable_by_key(|object| object.id);
    let sealed = uncovered
        .iter()
        .filter(|object| !is_covered(&covered, object))
        .map(|object| object.sealed_as(recovery, delta))
        .collect::<Res<Vec<_>>>()?;
    seal_batch(managed, recovery, &sealed).await?;
    let manifest = write_manifest(recovery, delta, request, &sealed).await?;
    Ok(receipt(delta, request, &sealed, &manifest, started))
}

async fn require_verified_base(db: &PgPool, base: Uuid) -> Res<()> {
    let verified: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.backup_generations
         WHERE id = $1 AND state = 'complete' AND verified_at IS NOT NULL)",
    )
    .bind(base.to_string())
    .fetch_one(db)
    .await?;
    verified.then_some(()).ok_or(Error::Missing)
}

/// Live managed objects that the base generation does not hold with the same proof.
///
/// One hash anti-join: a sequential pass of the live objects against the base's
/// `backup_objects` primary key (0.41 s for 241,874 objects on 16 Dec 2026; the
/// earlier id-ordered pages took 4.1 s in random heap reads). The result is
/// small: only what changed since the base.
async fn uncovered(db: &PgPool, base: Uuid) -> Res<Vec<LiveObject>> {
    Ok(sqlx::query_as(
        "SELECT o.id, o.bucket,
                CASE WHEN o.state = 'trashed' THEN o.trash_key ELSE o.object_key END AS key,
                o.size::bigint AS size, o.sha256::bytea AS sha256
         FROM checklist.objects o
         WHERE o.bucket_role = 'managed' AND o.state IN ('available', 'trashed')
           AND NOT EXISTS (SELECT 1 FROM checklist.backup_objects b
                           WHERE b.backup_id = $1 AND b.object_id = o.id
                             AND b.sha256 = o.sha256 AND b.size = o.size)",
    )
    .bind(base.to_string())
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

fn manifest_locator(recovery: &ExactStorage, delta: Uuid) -> Res<Locator> {
    recovery.locator(&format!("system/backups/{delta}/manifest/{delta}"))
}

/// Every object an earlier delta sealed, read back from its sealed manifest at the recorded digest.
async fn prior_cover(
    recovery: &ExactStorage,
    request: &DeltaRequest,
) -> Res<HashMap<Uuid, FileProof>> {
    let mut covered = HashMap::new();
    for (prior, digest) in &request.prior {
        let mut plain = Vec::new();
        recovery
            .open_backup_file(&manifest_locator(recovery, *prior)?)
            .await?
            .take(MAX_DELTA_MANIFEST + 1)
            .read_to_end(&mut plain)
            .await
            .map_err(unproved)?;
        if FileProof::of(&plain).sha256 != *digest {
            return Err(Error::Changed);
        }
        for object in parse_manifest(&plain, *prior, request.base)? {
            covered.insert(object.id, object.backup.proof);
        }
    }
    Ok(covered)
}

fn parse_manifest(plain: &[u8], delta: Uuid, base: Uuid) -> Res<Vec<ManifestObject>> {
    let mut lines = plain
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty());
    let header: DeltaHeader =
        serde_json::from_slice(lines.next().ok_or(Error::Unproved)?).map_err(unproved)?;
    let prefix = format!("system/backups/{delta}/managed/");
    let objects = lines
        .map(|line| serde_json::from_slice::<ManifestObject>(line).map_err(unproved))
        .collect::<Res<Vec<_>>>()?;
    let exact = header.format == DELTA_FORMAT
        && header.version == 1
        && header.delta == delta
        && header.base_generation == base
        && header.objects == objects.len() as u64
        && objects
            .iter()
            .all(|o| o.backup.locator.key() == format!("{prefix}{}", o.id));
    exact.then_some(objects).ok_or(Error::Unproved)
}

fn encode_manifest(delta: Uuid, request: &DeltaRequest, sealed: &[ManifestObject]) -> Res<Vec<u8>> {
    let header = DeltaHeader {
        format: DELTA_FORMAT.into(),
        version: 1,
        delta,
        base_generation: request.base,
        prior: request.prior.iter().map(|(id, _)| *id).collect(),
        objects: sealed.len() as u64,
        logical_bytes: sealed.iter().map(|o| o.backup.proof.bytes).sum(),
    };
    let mut bytes = serde_json::to_vec(&header).map_err(unproved)?;
    for object in sealed {
        bytes.push(b'\n');
        bytes.extend(serde_json::to_vec(object).map_err(unproved)?);
    }
    bytes.push(b'\n');
    Ok(bytes)
}

async fn write_manifest(
    recovery: &ExactStorage,
    delta: Uuid,
    request: &DeltaRequest,
    sealed: &[ManifestObject],
) -> Res<(Locator, FileProof)> {
    let locator = manifest_locator(recovery, delta)?;
    let proof = recovery
        .upload_bytes(&locator, &encode_manifest(delta, request, sealed)?)
        .await?;
    Ok((locator, proof))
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
