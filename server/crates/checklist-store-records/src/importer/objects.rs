use super::measurements::{active, observe};
use super::{Digest, Error, Importer, Result, budget::object_charge, bundle, digest};
use checklist_object_recovery::backups::{ExactStorage, FileProof, StoredObject};
use object_store::{
    Certificate, ClientOptions, ObjectStoreExt, RetryConfig,
    aws::{AmazonS3, AmazonS3Builder},
    multipart::MultipartStore,
    path::Path,
};
use ring::digest::{Context, SHA256};
use std::{
    fs::File,
    time::{Duration, Instant},
};
use tokio::io::AsyncReadExt;

const PART_BYTES: u64 = 8 * 1024 * 1024;
const MAX_PARTS: u64 = 10_000;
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
        let mut options = ClientOptions::new()
            .with_allow_http(endpoint.starts_with("http:"))
            .with_timeout(Duration::from_secs(60));
        if let Some(ca) = ca {
            for certificate in Certificate::from_pem_bundle(ca).map_err(|_| Error::Objects)? {
                options = options.with_root_certificate(certificate);
            }
        }
        let multipart = AmazonS3Builder::new()
            .with_endpoint(endpoint)
            .with_region(region)
            .with_bucket_name(bucket)
            .with_access_key_id(access)
            .with_secret_access_key(secret)
            .with_client_options(options)
            .with_retry(RetryConfig {
                max_retries: 0,
                ..Default::default()
            })
            .build()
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
        let locator = self
            .objects
            .exact
            .locator(&format!(
                "system/imports/{}/{}/namespace",
                self.destination.incarnation,
                super::hex(&self.bundle.manifest),
            ))
            .map_err(|_| Error::Objects)?;
        let object = StoredObject {
            locator,
            proof: FileProof::of(token.as_bytes()),
        };
        if !verified
            && mode == "importing"
            && allow_create
            && self.objects.exact.absent(&object.locator).await?
        {
            self.reserve_namespace().await?;
            let key = Path::parse(object.locator.key()).map_err(|_| Error::Objects)?;
            self.objects
                .multipart
                .put(&key, token.as_bytes().to_vec().into())
                .await
                .map_err(|error| multipart_error("namespace upload", error))?;
            observe(|stats| stats.object_written(object.proof.bytes, object.proof.bytes));
        }
        self.readback(&object, None).await?;
        if !verified {
            self.confirm_namespace(allow_create).await?;
        }
        Ok(())
    }

    async fn reserve_namespace(&self) -> Result<()> {
        let mut tx = self.begin_importing().await?;
        self.reserve(&mut tx, super::budget::NAMESPACE_BYTES)
            .await?;
        tx.commit().await?;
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
        if proof.bytes.div_ceil(PART_BYTES) > MAX_PARTS {
            return Err(Error::Invalid("object exceeds multipart part limit"));
        }
        let locator = self
            .objects
            .exact
            .locator(key)
            .map_err(|_| Error::Objects)?;
        let object = StoredObject { locator, proof };
        let path = Path::parse(key).map_err(|_| Error::Objects)?;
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
        let already_present = !self.objects.exact.absent(&object.locator).await?;
        observe_stage_recheck(phase, lookup_start);
        if already_present {
            return self
                .verify_existing_object(blob, &object, source, phase, verified)
                .await;
        }
        if verified || mode != "importing" {
            return Err(Error::Conflict("previously verified object is missing"));
        }
        if let Some(id) = upload {
            let started = Instant::now();
            match self.objects.multipart.abort_multipart(&path, &id).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(error) => return Err(multipart_error("abort", error)),
            }
            self.record_upload(key, None, false).await?;
            observe_stage_recheck(phase, started);
            observe(|stats| stats.s3_retries += 1);
        }

        let started = Instant::now();
        self.reserve_object(key, size, proof).await?;
        observe_stage_copy(phase, started);
        self.upload_object(key, &path, &object, source, phase).await
    }

    async fn verify_existing_object(
        &self,
        blob: &bundle::Blob,
        object: &StoredObject,
        mut source: File,
        phase: ObjectPhase,
        verified: bool,
    ) -> Result<()> {
        let started = Instant::now();
        bundle::verify_file(&mut source, blob)?;
        self.readback(object, Some(phase)).await?;
        if !verified {
            self.record_upload(object.locator.key(), None, true).await?;
        }
        if verified {
            observe_stage_recheck(phase, started);
        } else {
            observe_stage_verify(phase, started);
        }
        Ok(())
    }

    async fn reserve_object(&self, key: &str, size: i64, proof: FileProof) -> Result<()> {
        let mut tx = self.begin_importing().await?;
        self.reserve(&mut tx, object_charge(size)?).await?;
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
        key: &str,
        path: &Path,
        object: &StoredObject,
        source: File,
        phase: ObjectPhase,
    ) -> Result<()> {
        if object.proof.bytes <= PART_BYTES && !active() {
            self.objects
                .exact
                .upload_file(
                    &object.locator,
                    &super::files::descriptor_path(&source),
                    object.proof,
                )
                .await?;
            return self.record_upload(key, None, true).await;
        }
        let started = Instant::now();
        if object.proof.bytes <= PART_BYTES {
            self.upload_small(path, source, object.proof).await?;
            record_object_write(phase, object.proof.bytes);
        } else {
            let id = self.start_multipart(key, path).await?;
            self.upload_parts(path, &id, source, object, phase).await?;
        }
        observe_stage_copy(phase, started);
        let started = Instant::now();
        self.readback(object, Some(phase)).await?;
        self.record_upload(key, None, true).await?;
        observe_stage_verify(phase, started);
        Ok(())
    }

    async fn start_multipart(&self, key: &str, path: &Path) -> Result<String> {
        // Fence the key before asking Garage to create an upload.
        self.record_upload(key, Some(MULTIPART_PENDING), false)
            .await?;
        let id = self
            .objects
            .multipart
            .create_multipart(path)
            .await
            .map_err(|error| multipart_error("create", error))?;
        require_known_upload(Some(&id))?;
        self.record_upload(key, Some(&id), false).await?;
        Ok(id)
    }

    async fn readback(&self, object: &StoredObject, phase: Option<ObjectPhase>) -> Result<()> {
        self.objects
            .exact
            .verify(object)
            .await
            .map_err(|_| Error::ObjectStep {
                step: "object readback",
                reason: "length or digest unproved",
            })?;
        observe(|stats| {
            stats.object_read(object.proof.bytes);
            if matches!(phase, Some(ObjectPhase::Final)) {
                stats.final_object_bytes += object.proof.bytes;
            }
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
        self.objects
            .multipart
            .put(path, bytes.into())
            .await
            .map_err(|error| multipart_error("small object upload", error))?;
        Ok(())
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
        id: &str,
        file: File,
        object: &StoredObject,
        phase: ObjectPhase,
    ) -> Result<()> {
        let proof = object.proof;
        let mut file = tokio::fs::File::from_std(file);
        let mut hash = Context::new(&SHA256);
        let mut parts = Vec::new();
        let mut remaining = proof.bytes;
        let id = id.to_owned();
        while remaining > 0 {
            let count = remaining.min(PART_BYTES) as usize;
            let mut bytes = vec![0; count];
            file.read_exact(&mut bytes).await?;
            hash.update(&bytes);
            let part = self
                .objects
                .multipart
                .put_part(path, &id, parts.len(), bytes.into())
                .await
                .map_err(|error| multipart_error("part", error))?;
            record_object_write(phase, count as u64);
            parts.push(part);
            remaining -= count as u64;
        }
        if file.read(&mut [0]).await? != 0 || super::finish(hash) != proof.sha256 {
            return Err(Error::Conflict("source object digest or length"));
        }
        self.objects
            .multipart
            .complete_multipart(path, &id, parts)
            .await
            .map_err(|error| multipart_error("complete", error))?;
        Ok(())
    }
}

fn require_known_upload(upload: Option<&str>) -> Result<()> {
    if upload == Some(MULTIPART_PENDING) {
        return Err(Error::Unproved(
            "Garage multipart initiation outcome; discard disposable target",
        ));
    }
    Ok(())
}

fn observe_stage_recheck(phase: ObjectPhase, started: Instant) {
    if matches!(phase, ObjectPhase::Staging) {
        observe(|stats| stats.stage_recheck += started.elapsed());
    }
}

fn observe_stage_copy(phase: ObjectPhase, started: Instant) {
    if matches!(phase, ObjectPhase::Staging) {
        observe(|stats| stats.initial_object_copy += started.elapsed());
    }
}

fn observe_stage_verify(phase: ObjectPhase, started: Instant) {
    if matches!(phase, ObjectPhase::Staging) {
        observe(|stats| stats.initial_object_verify += started.elapsed());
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

fn multipart_error(step: &'static str, error: object_store::Error) -> Error {
    use object_store::Error::*;
    let reason = match error {
        NotFound { .. } => "not found",
        PermissionDenied { .. } => "refused",
        Unauthenticated { .. } => "unauthenticated",
        _ => "storage failure",
    };
    Error::ObjectStep { step, reason }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_create_without_saved_id_blocks_key_reuse() {
        assert!(require_known_upload(None).is_ok());
        assert!(require_known_upload(Some("known-upload-id")).is_ok());
        assert!(matches!(
            require_known_upload(Some(MULTIPART_PENDING)),
            Err(Error::Unproved(_))
        ));
    }
}
