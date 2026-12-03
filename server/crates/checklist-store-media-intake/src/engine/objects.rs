//! The 4A byte side and owner transfer grants for managed media originals.

use super::{
    Admission, Fault, Record,
    files::{FileVerifier, MediaFile, MediaInspection, SelectionRows},
    inspect, media, rule,
};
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
        let etag = self
            .maintenance
            .verified_etag(
                &locator,
                &ObjectProof {
                    bytes: file.size,
                    sha256,
                },
            )
            .await
            .ok()?;

        let path = Path::parse(file.key).ok()?;
        let source = inspect::Source {
            bucket: &self.bucket,
            path: &path,
            etag: &etag,
            size: file.size,
        };
        classify_verified(&source, file, permit).await
    }

    pub(super) async fn grant(
        &self,
        db: &mut PgConnection,
        auth: &Admission,
        target: &Record,
        original: media::reads::ManagedOriginal,
        seconds: u64,
    ) -> Result<Value, Fault> {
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
        let exact = json!({"media_target_id":target.id(),"object_version":original.version,
            "sha256":original.sha256});
        let scope = ring::digest::digest(
            &ring::digest::SHA256,
            &super::canonical(&json!([auth.binding, target.project(), exact, original.id])),
        );
        // Keep the reader hold through the latest 4A transfer deadline, including
        // an admission one instant before the URL expires.
        let expires: OffsetDateTime = sqlx::query_scalar(
            "WITH times AS (SELECT clock_timestamp() AS now), reader AS (
                INSERT INTO checklist.storage_holds
                    (id,project_id,object_id,revision,owner_reference_id,kind,state,expires_at,details)
                SELECT $1,$2,$3,1,$4,'reader','active',now+make_interval(secs=>$5+901),$6 FROM times
                RETURNING expires_at
             ), grant_row AS (
                INSERT INTO checklist.transfer_grants
                    (id,object_id,method,source_scope,generation,locator,expected_bytes,hold_id,
                     created_at,expires_at,issuer_id,issuer_generation)
                SELECT $7,$3,'GET',$8,$9,$10,$11,$1,now,
                    now+make_interval(secs=>$5),$12,$13 FROM times CROSS JOIN reader
                RETURNING expires_at
             )
             SELECT expires_at FROM grant_row",
        )
        .bind(&hold).bind(target.project()).bind(original.id).bind(&auth.principal)
        .bind(seconds as f64).bind(exact).bind(id).bind(scope.as_ref()).bind(project_grant)
        .bind(binding).bind(original.size).bind(&auth.issuer).bind(generation)
        .fetch_one(db).await?;
        original_response(original, signed, hold, expires)
    }
}

async fn classify_verified(
    source: &inspect::Source<'_>,
    file: MediaFile<'_>,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Option<MediaInspection> {
    if file.text_candidate() {
        let bytes = if file.size == 0 {
            Vec::new()
        } else {
            source.read(0, file.size).await?
        };
        return file
            .inspect_text(&bytes)
            .or(Some(MediaInspection::Invalid("MEDIA_INVALID_TEXT")));
    }
    let beginning = source.read(0, file.size.min(16)).await?;
    if beginning.starts_with(b"\x89PNG\r\n\x1a\n") || beginning.starts_with(b"\xff\xd8") {
        let bytes = source.read(0, file.size).await?;
        return tokio::task::spawn_blocking(move || {
            let _permit = permit;
            inspect::image(&bytes).then_some(MediaInspection::Image)
        })
        .await
        .ok()
        .flatten();
    }
    if beginning.starts_with(b"RIFF") && beginning.get(8..12) == Some(b"WAVE") {
        return Some(
            source
                .wave(&beginning)
                .await
                .map_or(MediaInspection::Invalid("MEDIA_INVALID_WAVE"), |()| {
                    MediaInspection::Audio
                }),
        );
    }
    if beginning.get(4..8) == Some(b"ftyp") {
        return Some(match source.movie().await {
            Some(Ok(())) => MediaInspection::Video,
            Some(Err(inspect::MovieIssue::UnsupportedCodec)) => {
                MediaInspection::Invalid("MEDIA_UNSUPPORTED_CODEC")
            }
            Some(Err(inspect::MovieIssue::Malformed)) | None => {
                MediaInspection::Invalid("MEDIA_INVALID_MOVIE")
            }
        });
    }
    None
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
        use checklist_domain::identity::identifier_valid;
        let seconds = self.seconds.unwrap_or(300);
        if ![
            &self.project_id,
            &self.round_id,
            &self.item_id,
            &self.target_id,
        ]
        .iter()
        .all(|id| identifier_valid(id))
            || self
                .representation
                .as_deref()
                .is_some_and(|repr| repr != "lease")
            || !(1..=300).contains(&seconds)
        {
            return Err(rule("INVALID_INPUT"));
        }
        Ok(seconds)
    }
}
