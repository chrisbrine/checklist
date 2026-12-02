//! The 4A byte side and owner transfer grants for managed media originals.

use super::{
    Admission, Fault, Record,
    files::{FileVerifier, MediaFile, MediaInspection},
    media, rule,
};
use checklist_objects::{
    backend::{BucketNames, Locator, Maintenance, ObjectProof, Signer, Transfer},
    s3::Bucket,
};
use futures_util::TryStreamExt;
use object_store::{ObjectStoreExt, path::Path};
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
        }
    }

    async fn classify_text(&self, file: MediaFile<'_>) -> Option<MediaInspection> {
        if !file.text_candidate() || file.bucket != self.buckets.managed() {
            return None;
        }
        let locator = Locator::new(file.bucket, file.key).ok()?;
        if !locator.is_final_managed() {
            return None;
        }
        let mut sha256 = [0; 32];
        for (index, byte) in sha256.iter_mut().enumerate() {
            *byte = u8::from_str_radix(file.sha256.get(2 * index..2 * index + 2)?, 16).ok()?;
        }
        self.maintenance
            .verify(
                &locator,
                &ObjectProof {
                    bytes: file.size,
                    sha256,
                },
            )
            .await
            .ok()?;

        // The 4A verifier returns proof, so read a bounded copy for UTF-8 validation.
        let path = Path::parse(file.key).ok()?;
        let mut stream = self.bucket.get(&path).await.ok()?.into_stream();
        let mut bytes = Vec::new();
        while let Some(part) = stream.try_next().await.ok()? {
            if bytes.len().checked_add(part.len())? as u64 > file.size {
                return None;
            }
            bytes.extend_from_slice(&part);
        }
        file.inspect_text(&bytes)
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
        let expiry = expires.format(&Rfc3339).map_err(|_| unavailable())?;
        Ok(json!({"lease_id":hold,"expires_at":expiry,
            "reference_id":original.id,"verified_original":false,
            "attachment":{"id":original.id,"object_version":original.version,
                "name":original.name,"size":original.size,"sha256":original.sha256},
            "transfer":{"url":signed.url.as_str(),"headers":headers,
                "expires_at":expiry}}))
    }
}

impl FileVerifier for MediaObjects {
    fn classify<'a>(
        &'a self,
        file: MediaFile<'a>,
    ) -> Pin<Box<dyn Future<Output = Option<MediaInspection>> + Send + 'a>> {
        Box::pin(self.classify_text(file))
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
