use super::{BucketNames, Error, Locator, ReadRange, keys::push_encoded_key, maintenance_client};
use aws_sdk_s3::Client;
#[cfg(feature = "difftest-fixture")]
use aws_sdk_s3::types::{
    BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule,
    LifecycleRuleFilter,
};
use ring::digest;
use sqlx::PgPool;

#[cfg(feature = "difftest-fixture")]
const RELEASED_TRASH: &str = "trash/expire/";

#[derive(PartialEq, Eq)]
pub struct ObjectProof {
    pub bytes: u64,
    pub sha256: [u8; 32],
}

pub struct MaintenanceEndpoint<'a> {
    pub url: &'a str,
    pub region: &'a str,
    pub key: &'a str,
    pub secret: &'a str,
    pub ca: Option<&'a [u8]>,
}

#[derive(Clone)]
pub struct Maintenance {
    client: Client,
    buckets: BucketNames,
    primary: PgPool,
}

impl Maintenance {
    pub fn primary(&self) -> &PgPool {
        &self.primary
    }

    /// Plain HTTP requires numeric loopback. Other endpoints require verified HTTPS.
    pub fn new(
        endpoint: MaintenanceEndpoint<'_>,
        buckets: BucketNames,
        primary: PgPool,
    ) -> Result<Self, Error> {
        let client = maintenance_client(
            endpoint.url,
            endpoint.region,
            endpoint.key,
            endpoint.secret,
            endpoint.ca,
        )?;
        Ok(Self {
            client,
            buckets,
            primary,
        })
    }

    async fn verified(&self, locator: &Locator, expected: &ObjectProof) -> Result<String, Error> {
        self.verify_stream(locator, expected, |_| {}).await
    }

    async fn hash_stream(
        &self, locator: &Locator, range: Option<(ReadRange, u64)>, expected_len: u64, mut accept: impl FnMut(&[u8]),
    ) -> Result<(Option<String>, digest::Digest), Error> {
        let mut req = self.client.get_object().bucket(locator.bucket()).key(locator.key());
        if let Some((slice, _)) = range { req = req.range(slice.header()); }
        let mut result = req.send().await.map_err(|e| {
            if e.as_service_error().is_some_and(|e| e.is_no_such_key()) { Error::Missing } else { Error::Store }
        })?;
        let expected_cr = range.map(|(slice, size)| slice.content_range(size));
        if result.content_length().and_then(|n| u64::try_from(n).ok()) != Some(expected_len)
            || result.content_range() != expected_cr.as_deref()
        { return Err(Error::Unverified); }
        let tag = result.e_tag().map(str::to_owned);
        let (mut hash, mut bytes) = (digest::Context::new(&digest::SHA256), 0u64);
        while let Some(chunk) = result.body.try_next().await.map_err(|_| Error::Store)? {
            bytes = bytes.checked_add(chunk.len() as u64).ok_or(Error::Unverified)?;
            if bytes > expected_len { return Err(Error::Unverified); }
            hash.update(&chunk);
            accept(&chunk);
        }
        if bytes != expected_len { return Err(Error::Unverified); }
        Ok((tag, hash.finish()))
    }

    async fn verify_stream(
        &self, locator: &Locator, expected: &ObjectProof, accept: impl FnMut(&[u8]),
    ) -> Result<String, Error> {
        let (tag, digest) = self.hash_stream(locator, None, expected.bytes, accept).await?;
        if digest.as_ref() != expected.sha256 { return Err(Error::Unverified); }
        tag.ok_or(Error::Unverified)
    }

    /// Compute the SHA-256 hex digest of an exact byte range of an immutable managed object.
    pub async fn range_sha256(
        &self, locator: &Locator, range: ReadRange, object_size: u64,
    ) -> Result<String, Error> {
        if locator.bucket() != self.buckets.managed() || !locator.is_final_managed() {
            return Err(Error::InvalidKey);
        }
        let len = range.end().checked_sub(range.start()).and_then(|d| d.checked_add(1))
            .filter(|_| range.end() < object_size).ok_or(Error::InvalidTransfer)?;
        let (_, digest) = self.hash_stream(locator, Some((range, object_size)), len, |_| {}).await?;
        Ok(digest.as_ref().iter().map(|b| format!("{b:02x}")).collect())
    }

    pub async fn verify(&self, locator: &Locator, expected: &ObjectProof) -> Result<(), Error> {
        self.verified(locator, expected).await.map(|_| ())
    }

    pub async fn verify_with_head(
        &self, locator: &Locator, expected: &ObjectProof, limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let mut head = Vec::with_capacity(limit.min(expected.bytes as usize));
        self.verify_stream(locator, expected, |chunk| {
            if head.len() < limit { head.extend_from_slice(&chunk[..(limit - head.len()).min(chunk.len())]); }
        }).await?;
        Ok(head)
    }

    /// Observe an exact catalog, immutable managed, or staging key. An
    /// unsupported backend version, transport or authority error proves no absence.
    pub async fn present(&self, locator: &Locator, catalog: bool) -> Result<bool, Error> {
        let object = locator.is_final_managed() || locator.staging_upload().is_some();
        let allowed = (catalog && locator.is_import_blob()) || (!catalog && object);
        if locator.bucket() != self.buckets.managed() || !allowed {
            return Err(Error::InvalidKey);
        }
        let observed = self
            .client
            .head_object()
            .bucket(locator.bucket())
            .key(locator.key())
            .send()
            .await;
        match observed {
            Ok(_) => Ok(true),
            Err(error)
                if error
                    .as_service_error()
                    .is_some_and(|error| error.is_not_found()) =>
            {
                // HEAD can use the same 404 shape for a missing bucket and a
                // missing key. The managed bucket must answer independently.
                self.client
                    .head_bucket()
                    .bucket(locator.bucket())
                    .send()
                    .await
                    .map_err(|_| Error::Store)?;
                Ok(false)
            }
            Err(_) => Err(Error::Store),
        }
    }

    /// Bind subsequent conditional metadata reads to the bytes that were just verified.
    pub async fn verified_etag(
        &self,
        locator: &Locator,
        expected: &ObjectProof,
    ) -> Result<String, Error> {
        self.verified(locator, expected).await
    }

    pub(crate) async fn put_report_staging(
        &self,
        locator: &Locator,
        proof: &ObjectProof,
        bytes: &[u8],
    ) -> Result<(), Error> {
        if locator.bucket() != self.buckets.managed()
            || locator.staging_upload().is_none()
            || bytes.len() as u64 != proof.bytes
            || proof.bytes > 64_000
            || digest::digest(&digest::SHA256, bytes).as_ref() != proof.sha256
        {
            return Err(Error::Unverified);
        }
        match self.verify(locator, proof).await {
            Ok(()) => return Ok(()),
            Err(Error::Missing) => (),
            Err(error) => return Err(error),
        }
        self.put_fresh(locator, proof, bytes.to_vec()).await
    }

    pub(crate) async fn read_staging(
        &self,
        locator: &Locator,
        proof: &ObjectProof,
        limit: u64,
    ) -> Result<Vec<u8>, Error> {
        if locator.bucket() != self.buckets.managed()
            || locator.staging_upload().is_none()
            || proof.bytes > limit
        {
            return Err(Error::Unverified);
        }
        let mut bytes = Vec::with_capacity(proof.bytes as usize);
        self.verify_stream(locator, proof, |part| bytes.extend_from_slice(part))
            .await?;
        Ok(bytes)
    }

    pub(crate) async fn finalize_icon(
        &self,
        (staging, destination): (&Locator, &Locator),
        (original, normalized): (&ObjectProof, &ObjectProof),
        bytes: Vec<u8>,
    ) -> Result<(), Error> {
        let upload = self.copy_upload(staging, destination)?;
        self.dispatch_copy(upload, staging, destination, original, Some(normalized))
            .await?;
        self.put_fresh(destination, normalized, bytes).await
    }

    async fn put_fresh(
        &self,
        locator: &Locator,
        proof: &ObjectProof,
        bytes: Vec<u8>,
    ) -> Result<(), Error> {
        let _reply = self
            .client
            .put_object()
            .bucket(locator.bucket())
            .key(locator.key())
            .if_none_match("*")
            .checksum_sha256(super::checksum(&proof.sha256))
            .body(aws_sdk_s3::primitives::ByteStream::from(bytes))
            .send()
            .await;
        self.verify(locator, proof).await
    }

    /// Dispatch one final copy for the durably claimed upload. Package 4A owns authorization,
    /// the `copying` transition, reconciliation of `copy_dispatched`, and publication.
    /// An unknown dispatch consumes this key. Reconcile its exact bytes before publishing,
    /// or reserve a new version. Never set a dispatched upload back to copying.
    pub async fn finalize(
        &self, staging: &Locator, final_key: &Locator, expected: &ObjectProof,
    ) -> Result<(), Error> {
        self.finalize_with_head(staging, final_key, expected, 0).await.map(|_| ())
    }

    pub async fn finalize_with_head(
        &self, staging: &Locator, final_key: &Locator, expected: &ObjectProof, limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let upload = self.copy_upload(staging, final_key)?;
        self.dispatch_copy(upload, staging, final_key, expected, None).await?;
        let tag = self.verified(staging, expected).await?;
        match self.client.head_object().bucket(final_key.bucket()).key(final_key.key()).send().await {
            Err(error) if error.as_service_error().is_some_and(|e| e.is_not_found()) => {}
            Ok(_) => return Err(Error::Conflict),
            Err(_) => return Err(Error::Store),
        }
        self.client.copy_object().copy_source(staging_path(staging)).copy_source_if_match(tag)
            .bucket(final_key.bucket()).key(final_key.key()).send().await.map_err(|_| Error::Store)?;
        self.verify_with_head(final_key, expected, limit).await
    }

    fn copy_upload(&self, staging: &Locator, destination: &Locator) -> Result<uuid::Uuid, Error> {
        if staging.bucket() != self.buckets.managed()
            || destination.bucket() != self.buckets.managed()
            || !destination.is_final_managed()
        {
            return Err(Error::InvalidKey);
        }
        staging.staging_upload().ok_or(Error::InvalidKey)
    }

    async fn dispatch_copy(
        &self,
        upload: uuid::Uuid,
        staging: &Locator,
        final_key: &Locator,
        expected: &ObjectProof,
        normalized: Option<&ObjectProof>,
    ) -> Result<(), Error> {
        let bytes = i64::try_from(expected.bytes).map_err(|_| Error::Unverified)?;
        // Garage has no immutable provider version or destination create-only CopyObject.
        // The unique object locator and this durable one-shot update are the writer fence.
        // No SQL transaction is retained during Garage I/O.
        let mut tx = self.primary.begin().await.map_err(|_| Error::Store)?;
        let object = sqlx::query_scalar::<_, uuid::Uuid>(
            "SELECT o.id FROM checklist.objects o JOIN checklist.uploads u ON u.object_id=o.id
             WHERE u.id=$1 AND o.bucket=$2 AND o.object_key=$3 FOR UPDATE OF o",
        )
        .bind(upload)
        .bind(final_key.bucket())
        .bind(final_key.key())
        .fetch_optional(&mut *tx)
        .await
        .map_err(|_| Error::Store)?
        .ok_or(Error::Conflict)?;
        let changed = sqlx::query(
            "UPDATE checklist.uploads u SET state='copy_dispatched', revision=u.revision+1
             FROM checklist.objects o WHERE u.id=$1 AND u.object_id=o.id AND o.id=$7 AND u.state='copying'
               AND u.staging_key=$2 AND u.staging_version IS NULL AND u.expires_at > clock_timestamp()
               AND o.bucket=$3 AND o.object_key=$4 AND o.bucket_role='managed' AND o.state='verifying'
               AND o.provider_version IS NULL AND o.size=$5 AND o.sha256=$6
               AND NOT EXISTS (SELECT 1 FROM checklist.uploads other
                               WHERE other.object_id=o.id AND other.id<>u.id)
               AND NOT EXISTS (
                 SELECT 1 FROM checklist.transfer_grants g
                 JOIN checklist.transfer_admissions a ON a.grant_id=g.id
                 WHERE g.upload_id=u.id AND a.finished_at IS NULL AND a.deadline > clock_timestamp()
               )",
        )
        .bind(upload).bind(staging.key()).bind(final_key.bucket()).bind(final_key.key())
        .bind(bytes).bind(expected.sha256.as_slice()).bind(object)
        .execute(&mut *tx).await.map_err(|_| Error::Store)?;
        if changed.rows_affected() != 1 {
            return Err(Error::Conflict);
        }

        if let Some(proof) = normalized {
            let bytes = i64::try_from(proof.bytes).map_err(|_| Error::Unverified)?;
            let changed = sqlx::query(
                "UPDATE checklist.objects SET size=$2,sha256=$3,revision=revision+1,updated_at=clock_timestamp()
                 WHERE id=$1 AND kind='project_icon'",
            )
            .bind(object)
            .bind(bytes)
            .bind(proof.sha256.as_slice())
            .execute(&mut *tx)
            .await
            .map_err(|_| Error::Store)?;
            if changed.rows_affected() != 1 {
                return Err(Error::Conflict);
            }
        }

        tx.commit().await.map_err(|_| Error::Store)
    }

    /// Provision this on the dedicated managed bucket. Replaces its lifecycle configuration.
    #[cfg(feature = "difftest-fixture")]
    pub async fn configure_released_trash_expiry(&self, days: i32) -> Result<(), Error> {
        if days < 1 {
            return Err(Error::InvalidConfiguration);
        }
        let rule = LifecycleRule::builder()
            .id("checklist-released-trash")
            .status(ExpirationStatus::Enabled)
            .filter(
                LifecycleRuleFilter::builder()
                    .prefix(RELEASED_TRASH)
                    .build(),
            )
            .expiration(LifecycleExpiration::builder().days(days).build())
            .build()
            .map_err(|_| Error::InvalidConfiguration)?;
        let config = BucketLifecycleConfiguration::builder()
            .rules(rule)
            .build()
            .map_err(|_| Error::InvalidConfiguration)?;
        self.client
            .put_bucket_lifecycle_configuration()
            .bucket(self.buckets.managed())
            .lifecycle_configuration(config)
            .send()
            .await
            .map_err(|_| Error::Store)?;
        Ok(())
    }
}

fn staging_path(locator: &Locator) -> String {
    // CopySource is a wire header with a percent-encoded path, without a query.
    // The locator forbids raw percent, backslash, traversal and controls.
    let mut path = String::with_capacity(locator.bucket().len() + locator.key().len() + 1);
    path.push_str(locator.bucket());
    path.push('/');
    push_encoded_key(&mut path, locator.key());
    path
}
