//! The 4A byte side and owner transfer grants for managed media originals.

use super::{
    Admission, Fault,
    files::{FileVerifier, MediaFile, MediaInspection, SelectionRows},
    inspect, media, rule,
};
use checklist_domain::identity::identifier_valid;
use checklist_object_operations::{
    backend::{BucketNames, Locator, Maintenance, ObjectProof, SignedTransfer, Signer, Transfer},
    s3::Bucket,
};
use object_store::path::Path;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

pub struct MediaObjects {
    maintenance: Arc<Maintenance>,
    bucket: Bucket,
    buckets: BucketNames,
    signer: Option<Signer>,
    inspections: Arc<tokio::sync::Semaphore>,
}

impl MediaObjects {
    /// Use the committed 4A clients. Supply a signer only for a qualified edge.
    pub fn new(
        maintenance: Arc<Maintenance>,
        bucket: Bucket,
        buckets: BucketNames,
        signer: Option<Signer>,
    ) -> Self {
        Self {
            maintenance,
            bucket,
            buckets,
            signer,
            inspections: Arc::new(tokio::sync::Semaphore::new(1)),
        }
    }

    pub async fn verify_approval(&self, bucket: &str, key: &str, size: i64, digest: &[u8]) -> bool {
        let Some((locator, bytes, sha256)) = (|| {
            let locator = Locator::new(bucket, key).ok()?;
            let bytes = u64::try_from(size).ok()?;
            let sha256 = digest.try_into().ok()?;
            (locator.is_final_managed()
                && locator.bucket() == self.buckets.managed()
                && bytes <= 500 * 1024 * 1024)
                .then_some((locator, bytes, sha256))
        })() else {
            return false;
        };
        let Ok(_permit) = self.inspections.try_acquire() else {
            return false;
        };
        matches!(
            tokio::time::timeout(
                Duration::from_secs(20),
                self.maintenance
                    .verify(&locator, &ObjectProof { bytes, sha256 }),
            )
            .await,
            Ok(Ok(()))
        )
    }

    pub async fn classify_selection(&self, rows: &mut SelectionRows) -> Result<(), Fault> {
        rows.classify_bounded(self).await
    }

    async fn classify(&self, file: MediaFile<'_>) -> Option<MediaInspection> {
        if file.size > 500 * 1024 * 1024 || file.bucket != self.buckets.managed() {
            return None;
        }
        let locator = Locator::new(file.bucket, file.key).ok()?;
        if !locator.is_final_managed() {
            return None;
        }
        let digest: checklist_domain::identity::Digest =
            serde_json::from_value(json!(file.sha256)).ok()?;
        let sha256 = digest.as_bytes().try_into().ok()?;
        let permit = self.inspections.clone().acquire_owned().await.ok()?;
        let size = file.size;
        let proof = ObjectProof {
            bytes: size,
            sha256,
        };
        let etag = self
            .maintenance
            .verified_etag(&locator, &proof)
            .await
            .ok()?;
        let path = Path::parse(file.key).ok()?;
        let source = inspect::Source {
            bucket: &self.bucket,
            path: &path,
            etag: &etag,
            size,
        };
        classify_verified(&source, file, permit).await
    }

    pub async fn grant_original(
        &self,
        db: &mut PgConnection,
        auth: &Admission,
        original: media::reads::ManagedOriginal,
        grant: OriginalGrant<'_>,
    ) -> Result<Value, Fault> {
        let OriginalGrant {
            project,
            target,
            seconds,
            example,
        } = grant;
        let unavailable = || rule("OBJECT_STORE_UNAVAILABLE");
        let signer = self.signer.as_ref().ok_or_else(unavailable)?;
        let locator = Locator::new(&original.bucket, &original.key).map_err(|_| unavailable())?;
        if locator.bucket() != self.buckets.managed() || !locator.is_final_managed() {
            return Err(unavailable());
        }
        let epoch = auth.binding["epoch"].as_i64().ok_or_else(unavailable)?;
        let generation = auth.binding["generation"]
            .as_i64()
            .ok_or_else(unavailable)?;
        let project_grant = auth.binding["grant"].as_i64().ok_or_else(unavailable)?;
        let id = Uuid::new_v4();
        let signed = signer
            .sign(
                id,
                epoch,
                locator,
                Transfer::Get { range: None },
                Duration::from_secs(seconds),
            )
            .await
            .map_err(|_| unavailable())?;
        let binding = serde_json::to_value(&signed.binding).map_err(|_| unavailable())?;
        let hold = Uuid::new_v4().to_string();
        let mut exact = json!({"media_target_id":target,"object_version":original.version,
            "sha256":original.sha256});
        if let Some(example) = example {
            exact["media_example"] = example;
        }
        let scope = reader_scope(auth, project, &exact, original.id);
        // Keep the reader hold through the latest 4A transfer deadline, including
        // an admission one instant before the URL expires.
        let expires: OffsetDateTime = sqlx::query_scalar(include_str!("grant_original.sql"))
            .bind(&hold)
            .bind(project)
            .bind(original.id)
            .bind(&auth.principal)
            .bind(seconds as f64)
            .bind(exact)
            .bind(id)
            .bind(scope.as_ref())
            .bind(project_grant)
            .bind(binding)
            .bind(original.size)
            .bind(&auth.issuer)
            .bind(generation)
            .fetch_one(db)
            .await?;
        original_response(original, signed, hold, expires)
    }
}

pub struct OriginalGrant<'a> {
    pub project: &'a str,
    pub target: &'a str,
    pub seconds: u64,
    pub example: Option<Value>,
}

fn reader_scope(
    auth: &Admission,
    project: &str,
    exact: &Value,
    object: Uuid,
) -> ring::digest::Digest {
    ring::digest::digest(
        &ring::digest::SHA256,
        &super::canonical(&json!([auth.binding, project, exact, object])),
    )
}

pub async fn release_original(
    db: &mut PgConnection,
    auth: &Admission,
    project: &str,
    id: Uuid,
) -> Result<Value, Fault> {
    let id = id.to_string();
    let generation = auth.binding["generation"].as_i64();
    let grant = auth.binding["grant"].as_i64();
    let (object, exact, recorded): (Uuid, Value, Vec<u8>) =
        sqlx::query_as(include_str!("release_original.sql"))
            .bind(project)
            .bind(&id)
            .bind(&auth.principal)
            .bind(&auth.issuer)
            .bind(generation)
            .bind(grant)
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(|| rule("NOT_FOUND"))?;
    if reader_scope(auth, project, &exact, object).as_ref() != recorded {
        return Err(rule("NOT_FOUND"));
    }
    let state = checklist_object_operations::reads::close_reader(db, &id, Some(object))
        .await
        .map_err(original_error)?;
    Ok(json!({"lease_id":id,"closed":true,"state":state}))
}

pub fn original_error(error: checklist_object_operations::versions::Error) -> Fault {
    use checklist_object_operations::versions::Error;
    match error {
        Error::Missing => rule("ORIGINAL_CLEANED"),
        Error::Store(error) => error.into(),
        _ => rule("OBJECT_STORE_UNAVAILABLE"),
    }
}

async fn classify_verified(
    source: &inspect::Source<'_>,
    file: MediaFile<'_>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Option<MediaInspection> {
    use MediaInspection::{Audio, Image, Invalid};
    if file.text_candidate() {
        let bytes = source.read_all().await?;
        return file
            .inspect_text(&bytes)
            .or(Some(Invalid("MEDIA_INVALID_TEXT")));
    }
    let head = source.read_initial().await?;
    if head.starts_with(b"\x89PNG\r\n\x1a\n") || head.starts_with(b"\xff\xd8") {
        let bytes = source.read_or_reuse(head).await?;
        return with_permit(permit, move || inspect::image(&bytes))
            .await?
            .then_some(Image);
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WAVE") {
        let wave = source.wave(&head).await;
        return Some(wave.map_or(Invalid("MEDIA_INVALID_WAVE"), |()| Audio));
    }
    if head.get(4..8) == Some(b"ftyp") {
        return classify_movie(source, &head, permit).await;
    }
    None
}

async fn with_permit<T: Send + 'static>(
    permit: tokio::sync::OwnedSemaphorePermit,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await
    .ok()
}

async fn classify_movie(
    source: &inspect::Source<'_>,
    head: &[u8],
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Option<MediaInspection> {
    use MediaInspection::{Invalid, Video};
    let Some(fetched) = source.fetch_movie(head).await else {
        return Some(Invalid("MEDIA_INVALID_MOVIE"));
    };
    Some(
        match with_permit(permit, move || fetched.validate()).await? {
            Ok(()) => Video,
            Err(inspect::MovieIssue::UnsupportedCodec) => Invalid("MEDIA_UNSUPPORTED_CODEC"),
            Err(inspect::MovieIssue::Malformed) => Invalid("MEDIA_INVALID_MOVIE"),
        },
    )
}

fn original_response(
    original: media::reads::ManagedOriginal,
    signed: SignedTransfer,
    hold: String,
    expires: OffsetDateTime,
) -> Result<Value, Fault> {
    let headers: Map<String, Value> = signed
        .headers
        .iter()
        .map(|(name, value)| {
            (
                name.to_string(),
                json!(value.to_str().expect("ASCII signed header")),
            )
        })
        .collect();
    let expiry = expires
        .format(&Rfc3339)
        .map_err(|_| rule("OBJECT_STORE_UNAVAILABLE"))?;
    Ok(json!({"lease_id":hold,"expires_at":expiry,
        "reference_id":original.id,"verified_original":false,
        "attachment":{"id":original.id,"object_version":original.version,
            "name":original.name,"size":original.size,"sha256":original.sha256},
        "transfer":{"url":signed.url.as_str(),"headers":headers,
            "expires_at":expiry}}))
}

impl FileVerifier for MediaObjects {
    fn classify<'a>(
        &'a self,
        file: MediaFile<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<MediaInspection>> + Send + 'a>> {
        Box::pin(async move {
            tokio::time::timeout(Duration::from_secs(30), MediaObjects::classify(self, file))
                .await
                .ok()
                .flatten()
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalRead {
    pub project_id: String,
    pub round_id: String,
    pub item_id: String,
    pub target_id: String,
    pub reference_id: Uuid,
    pub representation: Option<String>,
    pub seconds: Option<u64>,
}

impl OriginalRead {
    pub(super) fn seconds(&self) -> Result<u64, Fault> {
        if self.representation.as_deref().is_some_and(|m| m != "lease") {
            return Err(rule("INVALID_INPUT"));
        }
        let ids = [
            &self.project_id,
            &self.round_id,
            &self.item_id,
            &self.target_id,
        ];
        reader_seconds(ids, self.seconds)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExampleRead {
    pub project_id: String,
    pub round_id: String,
    pub target_id: String,
    pub decision_id: String,
    pub reference_id: Uuid,
    pub seconds: Option<u64>,
}

impl ExampleRead {
    pub fn seconds(&self) -> Result<u64, Fault> {
        let ids = [
            &self.project_id,
            &self.round_id,
            &self.target_id,
            &self.decision_id,
        ];
        reader_seconds(ids, self.seconds)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OriginalRelease {
    pub project_id: String,
    pub lease_id: Uuid,
}

fn reader_seconds(ids: [&String; 4], seconds: Option<u64>) -> Result<u64, Fault> {
    let seconds = seconds.unwrap_or(300);
    if !ids.into_iter().all(|id| identifier_valid(id)) || !(1..=300).contains(&seconds) {
        return Err(rule("INVALID_INPUT"));
    }
    Ok(seconds)
}
