use super::measurements::{Measurements, observe};
use super::{Digest, Error, Importer, Result, bundle, digest};
use checklist_move_json::limits::get as move_limit;
use checklist_object_recovery::backups::{ExactStorage, FileProof};
use object_store::{
    MultipartId, ObjectStoreExt, PutPayload,
    aws::AmazonS3,
    multipart::{MultipartStore, PartId},
    path::Path,
};
use ring::digest::{Context, SHA256};
use std::{
    fs::File,
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt;

mod requests;

use checklist_object_recovery::backups::move_requests;
use requests::request;

const MULTIPART_PENDING: &str = "checklist:multipart-initiation-pending";

#[derive(Clone, Copy)]
pub(super) enum ObjectPhase {
    Staging,
    Final,
}

#[derive(Clone)]
pub struct ImportStorage {
    pub(super) exact: ExactStorage,
    pub(super) namespace: Digest,
    multipart: AmazonS3,
}

impl ImportStorage {
    fn path(&self, key: &str) -> Result<Path> {
        self.exact.locator(key).map_err(|_| Error::Objects)?;
        Path::parse(key).map_err(|_| Error::Objects)
    }

    async fn put(&self, path: &Path, bytes: Vec<u8>, step: &'static str) -> Result<()> {
        let payload = PutPayload::from(bytes);
        request(step, true, async || {
            self.multipart.put(path, payload.clone()).await
        })
        .await?;
        Ok(())
    }

    async fn absent(&self, path: &Path) -> Result<bool> {
        request("object HEAD", true, async || {
            match self.multipart.head(path).await {
                Ok(_) => Ok(false),
                Err(object_store::Error::NotFound { .. }) => Ok(true),
                Err(error) => Err(error),
            }
        })
        .await
    }

    async fn read(&self, path: &Path, proof: FileProof) -> Result<()> {
        request("object readback", true, async || {
            move_requests::verify(&self.multipart, path, proof).await
        })
        .await
    }

    async fn create(&self, path: &Path) -> Result<String> {
        request("create", false, async || {
            self.multipart.create_multipart(path).await
        })
        .await
    }

    async fn part(
        &self,
        path: &Path,
        id: &MultipartId,
        index: usize,
        bytes: Vec<u8>,
    ) -> Result<PartId> {
        let payload = PutPayload::from(bytes);
        request("part", true, async || {
            self.multipart
                .put_part(path, id, index, payload.clone())
                .await
        })
        .await
    }

    async fn complete(&self, path: &Path, id: &MultipartId, mut parts: Vec<PartId>) -> Result<()> {
        request("complete", false, async || {
            self.multipart
                .complete_multipart(path, id, std::mem::take(&mut parts))
                .await
        })
        .await?;
        Ok(())
    }

    async fn abort(&self, path: &Path, id: &MultipartId) -> Result<()> {
        request("abort", false, async || {
            match self.multipart.abort_multipart(path, id).await {
                Err(object_store::Error::NotFound { .. }) => Ok(()),
                result => result,
            }
        })
        .await
    }

    pub fn connect(
        endpoint: &str,
        region: &str,
        access: &str,
        secret: &str,
        ca: Option<&[u8]>,
        bucket: &str,
    ) -> Result<Self> {
        let exact = ExactStorage::connect(endpoint, region, access, secret, ca, bucket)?;
        let endpoint = endpoint.trim_end_matches('/');
        let multipart = move_requests::connect(endpoint, region, access, secret, ca, bucket)
            .map_err(|_| Error::Objects)?;
        let namespace = digest(&super::canonical(&(
            "checklist-move-object-store-v1",
            endpoint,
            bucket,
        ))?);
        Ok(Self {
            exact,
            namespace,
            multipart,
        })
    }
}

impl Importer {
    pub(super) async fn verify_namespace(&self, allow_create: bool) -> Result<()> {
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        let (token, verified): (uuid::Uuid, bool) =
            sqlx::query_as("SELECT namespace_token,namespace_verified FROM checklist.move_import")
                .fetch_one(&mut *tx)
                .await?;
        tx.commit().await?;
        let key = format!(
            "system/imports/{}/{}/namespace",
            self.destination.incarnation,
            super::hex(&self.bundle.manifest)
        );
        let path = self.objects.path(&key)?;
        let proof = FileProof::of(token.as_bytes());
        if !verified && mode == "importing" && allow_create && self.objects.absent(&path).await? {
            let mut tx = self.begin_importing().await?;
            self.reserve(&mut tx, checklist_move_json::budget::NAMESPACE_BYTES)
                .await?;
            tx.commit().await?;
            self.objects
                .put(&path, token.as_bytes().to_vec(), "namespace upload")
                .await?;
            observe(|stats| stats.object_written(proof.bytes, proof.bytes));
        }
        self.readback(&path, proof, None).await?;
        if !verified {
            self.confirm_namespace(allow_create).await?;
        }
        Ok(())
    }

    async fn confirm_namespace(&self, allow_create: bool) -> Result<()> {
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        if mode != "importing" || !allow_create {
            return Err(Error::Unproved("verified object namespace"));
        }
        sqlx::query("UPDATE checklist.move_import SET namespace_verified=true")
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn ensure_object(
        &self,
        blob: &bundle::Blob,
        key: &str,
        phase: ObjectPhase,
    ) -> Result<()> {
        let lookup_start = Instant::now();
        let size = blob.bytes()?;
        let proof = FileProof {
            bytes: size as u64,
            sha256: blob.digest()?,
        };
        if proof.bytes
            > (move_limit("multipart_part_bytes") * move_limit("multipart_max_parts")) as u64
        {
            return Err(Error::Invalid("object exceeds multipart part limit"));
        }
        let path = self.objects.path(key)?;
        let (mut tx, mode) = self.begin().await?;
        self.require_capture(&mut tx).await?;
        let previous: Option<(bool, bool, Option<String>)> = sqlx::query_as(
            "SELECT digest=$2 AND bytes=$3,verified,upload_id FROM checklist.move_import_objects WHERE object_key=$1",
        ).bind(key).bind(&proof.sha256[..]).bind(size).fetch_optional(&mut *tx).await?;
        tx.commit().await?;
        let (matches, verified, upload) = previous.unwrap_or((true, false, None));
        if !matches {
            return Err(Error::Conflict("object journal digest or length"));
        }
        require_known_upload(upload.as_deref())?;
        let source = self.bundle.root.file(&blob.path)?;
        let already_present = !self.objects.absent(&path).await?;
        observe_stage(phase, lookup_start, |stats| &mut stats.stage_recheck);
        if already_present {
            return self
                .verify_existing_object(blob, (&path, proof), source, phase, verified)
                .await;
        }
        if verified || mode != "importing" {
            return Err(Error::Conflict("previously verified object is missing"));
        }
        if let Some(id) = upload {
            let started = Instant::now();
            self.objects.abort(&path, &id).await?;
            self.record_upload(key, None, false).await?;
            observe_stage(phase, started, |stats| &mut stats.stage_recheck);
            observe(|stats| stats.s3_retries += 1);
        }

        let started = Instant::now();
        self.reserve_object(key, size, proof).await?;
        observe_stage(phase, started, |stats| &mut stats.initial_object_copy);
        self.upload_object(&path, proof, source, phase).await
    }

    async fn verify_existing_object(
        &self,
        blob: &bundle::Blob,
        (path, proof): (&Path, FileProof),
        mut source: File,
        phase: ObjectPhase,
        verified: bool,
    ) -> Result<()> {
        let started = Instant::now();
        bundle::verify_file(&mut source, blob)?;
        self.readback(path, proof, Some(phase)).await?;
        if verified {
            observe_stage(phase, started, |stats| &mut stats.stage_recheck);
        } else {
            self.record_upload(path.as_ref(), None, true).await?;
            observe_stage(phase, started, |stats| &mut stats.initial_object_verify);
        }
        Ok(())
    }

    async fn reserve_object(&self, key: &str, size: i64, proof: FileProof) -> Result<()> {
        let mut tx = self.begin_importing().await?;
        self.reserve(&mut tx, checklist_move_json::budget::object_charge(size)?)
            .await?;
        sqlx::query(
            "INSERT INTO checklist.move_import_objects (object_key,digest,bytes) VALUES ($1,$2,$3)
             ON CONFLICT (object_key) DO NOTHING",
        )
        .bind(key)
        .bind(&proof.sha256[..])
        .bind(size)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn upload_object(
        &self,
        path: &Path,
        proof: FileProof,
        source: File,
        phase: ObjectPhase,
    ) -> Result<()> {
        let started = Instant::now();
        if proof.bytes <= move_limit("multipart_part_bytes") as u64 {
            self.upload_small(path, source, proof).await?;
            record_object_write(phase, proof.bytes);
        } else {
            let id = self.start_multipart(path).await?;
            self.upload_parts(path, &id, source, proof, phase).await?;
        }
        observe_stage(phase, started, |stats| &mut stats.initial_object_copy);
        let started = Instant::now();
        self.readback(path, proof, Some(phase)).await?;
        self.record_upload(path.as_ref(), None, true).await?;
        observe_stage(phase, started, |stats| &mut stats.initial_object_verify);
        Ok(())
    }

    async fn start_multipart(&self, path: &Path) -> Result<String> {
        // Fence the key before asking Garage to create an upload.
        self.record_upload(path.as_ref(), Some(MULTIPART_PENDING), false)
            .await?;
        let id = self.objects.create(path).await?;
        require_known_upload(Some(&id))?;
        self.record_upload(path.as_ref(), Some(&id), false).await?;
        Ok(id)
    }

    async fn readback(
        &self,
        path: &Path,
        proof: FileProof,
        phase: Option<ObjectPhase>,
    ) -> Result<()> {
        self.objects.read(path, proof).await?;
        let final_bytes = proof.bytes * u64::from(matches!(phase, Some(ObjectPhase::Final)));
        observe(|stats| {
            stats.object_read(proof.bytes);
            stats.final_object_bytes += final_bytes;
        });
        Ok(())
    }

    async fn upload_small(&self, path: &Path, source: File, proof: FileProof) -> Result<()> {
        let mut bytes = Vec::with_capacity(proof.bytes as usize);
        tokio::fs::File::from_std(source)
            .take(proof.bytes + 1)
            .read_to_end(&mut bytes)
            .await?;
        if FileProof::of(&bytes) != proof {
            return Err(Error::Conflict("source object digest or length"));
        }
        self.objects.put(path, bytes, "small object upload").await
    }

    async fn record_upload(&self, key: &str, upload: Option<&str>, verified: bool) -> Result<()> {
        let mut tx = self.begin_importing().await?;
        let updated = sqlx::query(
            "UPDATE checklist.move_import_objects SET upload_id=$2,verified=$3 WHERE object_key=$1 AND NOT verified",
        ).bind(key).bind(upload).bind(verified).execute(&mut *tx).await?;
        if updated.rows_affected() != 1 {
            return Err(Error::Unproved("reserved object journal entry"));
        }
        tx.commit().await?;
        Ok(())
    }

    async fn upload_parts(
        &self,
        path: &Path,
        id: &MultipartId,
        file: File,
        proof: FileProof,
        phase: ObjectPhase,
    ) -> Result<()> {
        let mut file = tokio::fs::File::from_std(file);
        let mut hash = Context::new(&SHA256);
        let mut parts = Vec::new();
        let mut remaining = proof.bytes;
        while remaining > 0 {
            let count = remaining.min(move_limit("multipart_part_bytes") as u64) as usize;
            let mut bytes = vec![0; count];
            file.read_exact(&mut bytes).await?;
            hash.update(&bytes);
            let part = self.objects.part(path, id, parts.len(), bytes).await?;
            record_object_write(phase, count as u64);
            parts.push(part);
            remaining -= count as u64;
        }
        if file.read(&mut [0]).await? != 0 || super::finish(hash) != proof.sha256 {
            return Err(Error::Conflict("source object digest or length"));
        }
        self.objects.complete(path, id, parts).await
    }
}

fn require_known_upload(upload: Option<&str>) -> Result<()> {
    match upload {
        Some(MULTIPART_PENDING) => Err(Error::Unproved(
            "Garage multipart initiation outcome; discard disposable target",
        )),
        _ => Ok(()),
    }
}

fn observe_stage(
    phase: ObjectPhase,
    started: Instant,
    field: impl FnOnce(&mut Measurements) -> &mut Duration,
) {
    if matches!(phase, ObjectPhase::Staging) {
        observe(|stats| *field(stats) += started.elapsed());
    }
}

fn record_object_write(phase: ObjectPhase, bytes: u64) {
    observe(|stats| {
        stats.object_written(bytes, bytes);
        if matches!(phase, ObjectPhase::Final) {
            stats.final_object_bytes += bytes;
        }
    });
}

#[cfg(test)]
mod tests;
