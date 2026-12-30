use super::{BucketNames, Error, Locator, maintenance_client};
use aws_sdk_s3::Client;
#[cfg(feature = "difftest-fixture")]
use aws_sdk_s3::types::{
    BucketLifecycleConfiguration, ExpirationStatus, LifecycleExpiration, LifecycleRule,
    LifecycleRuleFilter,
};
use sqlx::PgPool;

mod managed;
mod ranges;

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
        e: MaintenanceEndpoint<'_>,
        buckets: BucketNames,
        primary: PgPool,
    ) -> Result<Self, Error> {
        let client = maintenance_client(e.url, e.region, e.key, e.secret, e.ca)?;
        Ok(Self {
            client,
            buckets,
            primary,
        })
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
        (locator.staging_upload().is_some() && proof.bytes <= 64_000)
            .then_some(())
            .ok_or(Error::Unverified)?;
        self.put_verified_if_absent(locator, proof, bytes).await
    }

    pub(crate) async fn read_staging(
        &self,
        locator: &Locator,
        proof: &ObjectProof,
        limit: u64,
    ) -> Result<Vec<u8>, Error> {
        let ok = locator.bucket() == self.buckets.managed()
            && locator.staging_upload().is_some()
            && proof.bytes <= limit;
        ok.then_some(()).ok_or(Error::Unverified)?;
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
        let started = std::time::Instant::now();
        let reply = self
            .client
            .put_object()
            .bucket(locator.bucket())
            .key(locator.key())
            .if_none_match("*")
            .checksum_sha256(super::checksum(&proof.sha256))
            .body(aws_sdk_s3::primitives::ByteStream::from(bytes))
            .send()
            .await;
        super::metrics::record_s3_op(super::metrics::S3Op::Put, reply.is_ok(), started.elapsed());
        self.verify(locator, proof).await
    }

    /// Dispatch one final copy for the durably claimed upload. Package 4A owns authorization,
    /// the `copying` transition, reconciliation of `copy_dispatched`, and publication.
    /// An unknown dispatch consumes this key. Reconcile its exact bytes before publishing,
    /// or reserve a new version. Never set a dispatched upload back to copying.
    pub async fn finalize(
        &self,
        staging: &Locator,
        final_key: &Locator,
        expected: &ObjectProof,
    ) -> Result<(), Error> {
        self.finalize_with_head(staging, final_key, expected, 0)
            .await
            .map(|_| ())
    }

    pub async fn finalize_with_head(
        &self,
        staging: &Locator,
        final_key: &Locator,
        expected: &ObjectProof,
        limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let upload = self.copy_upload(staging, final_key)?;
        self.dispatch_copy(upload, staging, final_key, expected, None)
            .await?;
        self.copy_staged_with_head(staging, final_key, expected, limit)
            .await
    }

    pub(super) async fn copy_staged_with_head(
        &self,
        staging: &Locator,
        final_key: &Locator,
        expected: &ObjectProof,
        limit: usize,
    ) -> Result<Vec<u8>, Error> {
        let tag =
            super::head_verified_etag(&self.client, staging, expected.bytes, &expected.sha256)
                .await?;
        if !super::object_absent(&self.client, final_key).await? {
            return Err(Error::Conflict);
        }
        super::copy_object_conditional(&self.client, staging, final_key, tag).await?;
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
        let store = |_| Error::Store;
        let bytes = i64::try_from(expected.bytes).map_err(|_| Error::Unverified)?;
        // Garage has no immutable provider version or destination create-only CopyObject.
        // The unique object locator and this durable one-shot update are the writer fence.
        // No SQL transaction is retained during Garage I/O.
        let mut tx = self.primary.begin().await.map_err(store)?;
        let object = sqlx::query_scalar::<_, uuid::Uuid>(
            "SELECT o.id FROM checklist.objects o JOIN checklist.uploads u ON u.object_id=o.id
             WHERE u.id=$1 AND o.bucket=$2 AND o.object_key=$3 FOR UPDATE OF o",
        )
        .bind(upload)
        .bind(final_key.bucket())
        .bind(final_key.key())
        .fetch_optional(&mut *tx)
        .await
        .map_err(store)?
        .ok_or(Error::Conflict)?;
        let n = sqlx::query(include_str!("copy_dispatch.sql"))
            .bind(upload)
            .bind(staging.key())
            .bind(final_key.bucket())
            .bind(final_key.key())
            .bind(bytes)
            .bind(expected.sha256.as_slice())
            .bind(object)
            .execute(&mut *tx)
            .await
            .map_err(store)?
            .rows_affected();
        (n == 1).then_some(()).ok_or(Error::Conflict)?;
        if let Some(proof) = normalized {
            let bytes = i64::try_from(proof.bytes).map_err(|_| Error::Unverified)?;
            let n = sqlx::query(
                "UPDATE checklist.objects SET size=$2,sha256=$3,revision=revision+1,updated_at=clock_timestamp()
                 WHERE id=$1 AND kind='project_icon'",
            )
            .bind(object)
            .bind(bytes)
            .bind(proof.sha256.as_slice())
            .execute(&mut *tx)
            .await
            .map_err(store)?
            .rows_affected();
            (n == 1).then_some(()).ok_or(Error::Conflict)?;
        }
        tx.commit().await.map_err(store)
    }
    #[cfg(feature = "difftest-fixture")]
    pub async fn configure_released_trash_expiry(&self, days: i32) -> Result<(), Error> {
        let err = |_| Error::InvalidConfiguration;
        (days >= 1)
            .then_some(())
            .ok_or(Error::InvalidConfiguration)?;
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
            .map_err(err)?;
        let cfg = BucketLifecycleConfiguration::builder()
            .rules(rule)
            .build()
            .map_err(err)?;
        let req = self
            .client
            .put_bucket_lifecycle_configuration()
            .bucket(self.buckets.managed());
        req.lifecycle_configuration(cfg)
            .send()
            .await
            .map_err(|_| Error::Store)
            .map(|_| ())
    }
}
