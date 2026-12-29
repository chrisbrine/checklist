//! Sealed delta manifest encoding, decoding, and prior-delta verification.
use checklist_object_operations::{
    StorageError as Error,
    backend::Locator,
    backups::{ExactStorage, FileProof, StoredObject},
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

use crate::{DeltaRequest, Res, unproved};

pub(crate) const DELTA_FORMAT: &str = "checklist-object-delta";
pub(crate) const MAX_DELTA_MANIFEST: u64 = 64 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DeltaHeader {
    pub(crate) format: String,
    pub(crate) version: u32,
    pub(crate) delta: Uuid,
    pub(crate) base_generation: Uuid,
    pub(crate) prior: Vec<Uuid>,
    pub(crate) objects: u64,
    pub(crate) logical_bytes: u64,
}

/// One sealed copy; the same row shape as a generation manifest's managed rows.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ManifestObject {
    pub(crate) id: Uuid,
    pub(crate) source: Locator,
    pub(crate) backup: StoredObject,
}

pub(crate) fn manifest_locator(recovery: &ExactStorage, delta: Uuid) -> Res<Locator> {
    recovery.locator(&format!("system/backups/{delta}/manifest/{delta}"))
}

/// Every object an earlier delta sealed, read back from its sealed manifest at the recorded digest.
pub(crate) async fn prior_cover(
    recovery: &ExactStorage,
    request: &DeltaRequest,
) -> Res<HashMap<Uuid, FileProof>> {
    let mut seen = HashSet::from([request.base]);
    let mut covered = HashMap::new();
    for (prior, digest) in &request.prior {
        if !seen.insert(*prior) {
            return Err(Error::Unproved);
        }
        let mut plain = Vec::new();
        recovery
            .open_backup_file(&manifest_locator(recovery, *prior)?)
            .await?
            .take(MAX_DELTA_MANIFEST + 1)
            .read_to_end(&mut plain)
            .await
            .map_err(unproved)?;
        for object in
            verify_prior_manifest(&plain, *digest, *prior, request.base, recovery.bucket())?
        {
            covered.insert(object.id, object.backup.proof);
        }
    }
    Ok(covered)
}

pub(crate) fn verify_prior_manifest(
    plain: &[u8],
    digest: [u8; 32],
    delta: Uuid,
    base: Uuid,
    recovery_bucket: &str,
) -> Res<Vec<ManifestObject>> {
    if plain.len() as u64 > MAX_DELTA_MANIFEST {
        return Err(Error::Unproved);
    }
    if FileProof::of(plain).sha256 != digest {
        return Err(Error::Changed);
    }
    parse_manifest(plain, delta, base, recovery_bucket)
}

pub(crate) fn parse_manifest(
    plain: &[u8],
    delta: Uuid,
    base: Uuid,
    recovery_bucket: &str,
) -> Res<Vec<ManifestObject>> {
    let mut lines = plain
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty());
    let header: DeltaHeader =
        serde_json::from_slice(lines.next().ok_or(Error::Unproved)?).map_err(unproved)?;
    let prefix = format!("system/backups/{delta}/managed/");
    let objects = lines
        .map(|line| serde_json::from_slice::<ManifestObject>(line).map_err(unproved))
        .collect::<Res<Vec<_>>>()?;
    let logical_bytes = objects
        .iter()
        .try_fold(0u64, |sum, o| sum.checked_add(o.backup.proof.bytes));
    let exact = header.format == DELTA_FORMAT
        && header.version == 1
        && header.delta == delta
        && header.base_generation == base
        && header.objects == objects.len() as u64
        && logical_bytes == Some(header.logical_bytes)
        && objects.windows(2).all(|pair| pair[0].id < pair[1].id)
        && objects.iter().all(|o| {
            o.backup.locator.bucket() == recovery_bucket
                && o.backup.locator.key() == format!("{prefix}{}", o.id)
        });
    exact.then_some(objects).ok_or(Error::Unproved)
}

pub(crate) fn encode_manifest_to(
    delta: Uuid,
    request: &DeltaRequest,
    sealed: &[ManifestObject],
    mut writer: impl std::io::Write,
) -> Res<u64> {
    let logical_bytes = sealed
        .iter()
        .try_fold(0u64, |sum, o| sum.checked_add(o.backup.proof.bytes))
        .ok_or(Error::Unproved)?;
    let header = DeltaHeader {
        format: DELTA_FORMAT.into(),
        version: 1,
        delta,
        base_generation: request.base,
        prior: request.prior.iter().map(|(id, _)| *id).collect(),
        objects: sealed.len() as u64,
        logical_bytes,
    };
    let mut bounded = BoundedWriter {
        inner: &mut writer,
        written: 0,
        limit: MAX_DELTA_MANIFEST,
    };
    serde_json::to_writer(&mut bounded, &header).map_err(unproved)?;
    std::io::Write::write_all(&mut bounded, b"\n").map_err(unproved)?;
    for object in sealed {
        serde_json::to_writer(&mut bounded, object).map_err(unproved)?;
        std::io::Write::write_all(&mut bounded, b"\n").map_err(unproved)?;
    }
    Ok(bounded.written)
}

struct BoundedWriter<W> {
    inner: W,
    written: u64,
    limit: u64,
}

impl<W: std::io::Write> std::io::Write for BoundedWriter<W> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let next = self
            .written
            .checked_add(buf.len() as u64)
            .filter(|&n| n <= self.limit)
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::WriteZero))?;
        self.inner.write_all(buf)?;
        self.written = next;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

pub(crate) fn encode_manifest(
    delta: Uuid,
    request: &DeltaRequest,
    sealed: &[ManifestObject],
) -> Res<Vec<u8>> {
    let cap = sealed
        .len()
        .saturating_mul(256)
        .saturating_add(256)
        .min(MAX_DELTA_MANIFEST as usize);
    let mut bytes = Vec::with_capacity(cap);
    encode_manifest_to(delta, request, sealed, &mut bytes)?;
    Ok(bytes)
}

pub(crate) async fn write_manifest(
    recovery: &ExactStorage,
    delta: Uuid,
    request: &DeltaRequest,
    sealed: &[ManifestObject],
) -> Res<(Locator, FileProof)> {
    let locator = manifest_locator(recovery, delta)?;
    let bytes = encode_manifest(delta, request, sealed)?;
    let proof = recovery.upload_bytes(&locator, &bytes).await?;
    Ok((locator, proof))
}
