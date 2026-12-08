//! Object copies in batches: one transaction per journal step, bounded
//! concurrent Garage requests and no open transaction during Garage I/O.

use super::{ObjectPhase, observe_stage, require_known_upload};
use crate::importer::{Error, Importer, Result, bundle, measurements::observe};
use checklist_move_json::{budget::object_charge, limits::get as move_limit};
use checklist_object_recovery::backups::FileProof;
use futures_util::{StreamExt, TryStreamExt, stream};
use std::{collections::HashMap, time::Instant};

const BATCH: usize = 512;
const PARALLEL: usize = 16;

/// A journal row: key, digest, length, verified and upload ID.
type Journal = (String, Vec<u8>, i64, bool, Option<String>);

struct Item<'a> {
    blob: &'a bundle::Blob,
    key: String,
    path: object_store::path::Path,
    proof: FileProof,
    verified: bool,
    upload: Option<String>,
}

/// Objects waiting for their batch. A repeated key closes the batch first, so
/// it sees the effects of its first copy, as a serial copy would.
pub(in crate::importer) struct ObjectBatch<'a>(ObjectPhase, Vec<Item<'a>>);

impl ObjectBatch<'_> {
    pub(in crate::importer) fn new(phase: ObjectPhase) -> Self {
        Self(phase, Vec::with_capacity(BATCH))
    }
}

impl Importer {
    pub(in crate::importer) async fn push_object<'a>(
        &self,
        batch: &mut ObjectBatch<'a>,
        blob: &'a bundle::Blob,
        key: String,
    ) -> Result<()> {
        let proof = FileProof {
            bytes: blob.bytes()? as u64,
            sha256: blob.digest()?,
        };
        if proof.bytes
            > (move_limit("multipart_part_bytes") * move_limit("multipart_max_parts")) as u64
        {
            return Err(Error::Invalid("object exceeds multipart part limit"));
        }
        let path = self.objects.path(&key)?;
        if batch.1.len() == BATCH || batch.1.iter().any(|item| item.key == key) {
            self.finish_objects(batch).await?;
        }
        let (verified, upload) = (false, None);
        batch.1.push(Item {
            blob,
            key,
            path,
            proof,
            verified,
            upload,
        });
        Ok(())
    }

    /// Copy, or recheck, every object of the batch and leave the batch empty.
    pub(in crate::importer) async fn finish_objects(
        &self,
        batch: &mut ObjectBatch<'_>,
    ) -> Result<()> {
        let (phase, mut items) = (batch.0, std::mem::take(&mut batch.1));
        if items.is_empty() {
            return Ok(());
        }
        let started = Instant::now();
        let mode = self.read_journal(&mut items).await?;
        let present: Vec<bool> = stream::iter(&items)
            .map(|item| self.probe(item, phase))
            .buffered(PARALLEL)
            .try_collect()
            .await?;
        observe_stage(phase, started, |stats| &mut stats.stage_recheck);
        let (found, copies): (Vec<_>, Vec<_>) = items.iter().zip(present).partition(|row| row.1);
        let copies: Vec<&Item> = copies.into_iter().map(|(item, _)| item).collect();
        if copies.iter().any(|item| item.verified) || (!copies.is_empty() && mode != "importing") {
            return Err(Error::Conflict("previously verified object is missing"));
        }
        for (item, id) in copies
            .iter()
            .filter_map(|item| Some((item, item.upload.as_ref()?)))
        {
            self.objects.abort(&item.path, id).await?;
            self.record_upload(&item.key, None, false).await?;
            observe(|stats| stats.s3_retries += 1);
        }
        let unmarked = found.iter().filter(|(item, _)| !item.verified);
        let mut marks: Vec<&str> = unmarked.map(|(item, _)| item.key.as_str()).collect();
        let started = Instant::now();
        self.reserve_objects(&copies).await?;
        stream::iter(&copies)
            .map(|item| async move {
                let source = self.bundle.root.file(&item.blob.path)?;
                self.copy_object(&item.path, item.proof, source, phase)
                    .await
            })
            .buffer_unordered(PARALLEL)
            .try_collect::<()>()
            .await?;
        observe_stage(phase, started, |stats| &mut stats.initial_object_copy);
        let started = Instant::now();
        marks.extend(copies.iter().map(|item| item.key.as_str()));
        self.mark_verified(&marks).await?;
        observe_stage(phase, started, |stats| &mut stats.initial_object_verify);
        Ok(())
    }

    /// Read the journal row of each object.
    async fn read_journal(&self, items: &mut [Item<'_>]) -> Result<String> {
        let keys: Vec<&str> = items.iter().map(|item| item.key.as_str()).collect();
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        let rows: Vec<Journal> = sqlx::query_as(
            "SELECT object_key,digest,bytes,verified,upload_id FROM checklist.move_import_objects
             WHERE object_key=ANY($1)",
        )
        .bind(&keys)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        let mut saved: HashMap<_, _> = rows.into_iter().map(|row| (row.0.clone(), row)).collect();
        for item in items {
            check_journal(item, saved.remove(&item.key))?;
        }
        Ok(mode)
    }

    /// Whether the object is present. A present object must match its local
    /// bytes and its stored copy.
    async fn probe(&self, item: &Item<'_>, phase: ObjectPhase) -> Result<bool> {
        if self.objects.absent(&item.path).await? {
            return Ok(false);
        }
        let mut source = self.bundle.root.file(&item.blob.path)?;
        bundle::verify_file(&mut source, item.blob)?;
        self.readback(&item.path, item.proof, Some(phase)).await?;
        Ok(true)
    }

    async fn reserve_objects(&self, copies: &[&Item<'_>]) -> Result<()> {
        if copies.is_empty() {
            return Ok(());
        }
        let mut charge = 0i64;
        for item in copies {
            let next = object_charge(item.proof.bytes as i64)?;
            charge = charge.checked_add(next).ok_or(Error::StagingBudget)?;
        }
        let keys: Vec<&str> = copies.iter().map(|item| item.key.as_str()).collect();
        let digests: Vec<&[u8]> = copies.iter().map(|item| &item.proof.sha256[..]).collect();
        let sizes: Vec<i64> = copies.iter().map(|item| item.proof.bytes as i64).collect();
        let mut tx = self.begin_importing().await?;
        self.reserve(&mut tx, charge).await?;
        sqlx::query(
            "INSERT INTO checklist.move_import_objects (object_key,digest,bytes)
             SELECT * FROM unnest($1::text[],$2::bytea[],$3::bigint[]) ON CONFLICT (object_key) DO NOTHING",
        )
        .bind(&keys)
        .bind(&digests)
        .bind(&sizes)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn mark_verified(&self, keys: &[&str]) -> Result<()> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut tx = self.begin_importing().await?;
        let updated = sqlx::query(
            "UPDATE checklist.move_import_objects SET upload_id=NULL,verified=true
             WHERE object_key=ANY($1) AND NOT verified",
        )
        .bind(keys)
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != keys.len() as u64 {
            return Err(Error::Unproved("reserved object journal entry"));
        }
        tx.commit().await?;
        Ok(())
    }
}

/// A saved row needs the same digest and length, and a known upload.
fn check_journal(item: &mut Item<'_>, row: Option<Journal>) -> Result<()> {
    let Some((_, digest, bytes, verified, upload)) = row else {
        return Ok(());
    };
    if digest != item.proof.sha256 || bytes as u64 != item.proof.bytes {
        return Err(Error::Conflict("object journal digest or length"));
    }
    require_known_upload(upload.as_deref())?;
    (item.verified, item.upload) = (verified, upload);
    Ok(())
}
