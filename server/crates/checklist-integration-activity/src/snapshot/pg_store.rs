//! PostgreSQL-backed `SnapshotAttachmentStore` storing bounded compact snapshot
//! summaries in `checklist.attachments.details["inline_snapshot_summary"]` and
//! coordinating backing `checklist.objects` / `checklist.object_references` rows
//! when managed S3 object storage is configured (`CL-750`, `CL-997`).

mod objects;

pub use objects::{PreparedSnapshotTarget, SnapshotObjectLocator, SnapshotObjectWrite};

use std::collections::BTreeSet;
use std::sync::Arc;

use checklist_store_core::{Lane, Primary};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::error::ActivityError;
use crate::model::PriorExternalSnapshot;
use crate::snapshot::{
    SnapshotAttachmentStore, SnapshotFuture, SnapshotWriteRequest, StoredSnapshotAttachment,
    parse_prior_snapshot,
};

const MAX_INLINE_LABELS: usize = 200;
const MAX_INLINE_COMMENT_IDS: usize = 1_000;

const LOAD_INLINE_SNAPSHOT_SQL: &str = "SELECT details->'inline_snapshot_summary'
     FROM checklist.attachments
     WHERE task_id = $3 AND id = $2 AND project_id = $1 AND unlinked = false";

const UPDATE_INLINE_SNAPSHOT_SQL: &str = "UPDATE checklist.attachments
     SET name = $4,
         revision = revision + 1,
         sha256 = $5,
         size = $6,
         details = $7,
         availability = 'available',
         unlinked = false
     WHERE project_id = $1 AND id = $2 AND task_id = $3
     RETURNING id::text";

const SAVE_INLINE_SNAPSHOT_SQL: &str = "INSERT INTO checklist.attachments (
         project_id, task_id, id, artifact_id, name, mode, availability,
         revision, sha256, size, details, created_at
     ) VALUES (
         $1, $2, $3, $3, $4, 'managed', 'available',
         1, $5, $6, $7, clock_timestamp()
     )";

/// PostgreSQL-backed `SnapshotAttachmentStore` persisting compact
/// `PriorExternalSnapshot` summaries in `checklist.attachments.details`,
/// updating `existing_attachment_id` in place instead of inserting duplicates.
#[derive(Clone)]
pub struct PgDetailsSnapshotStore {
    pub(super) primary: Arc<Primary>,
}

impl PgDetailsSnapshotStore {
    /// Construct a PostgreSQL-backed snapshot summary store over `primary`.
    pub fn new(primary: Arc<Primary>) -> Self {
        Self { primary }
    }

    async fn load_inline(
        &self,
        target: (&str, &str, &str),
    ) -> Result<Option<Vec<u8>>, ActivityError> {
        let (project_id, task_id, attachment_id) = target;
        let (mut tx, _) = self.primary.begin(Lane::Read).await?;
        let row = sqlx::query_scalar::<_, Option<Value>>(LOAD_INLINE_SNAPSHOT_SQL)
            .bind(project_id)
            .bind(attachment_id)
            .bind(task_id)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        let Some(val) = row.flatten().filter(|v| !v.is_null()) else {
            return Ok(None);
        };
        serde_json::to_vec(&val)
            .map(Some)
            .map_err(|err| ActivityError::Serialization(format!("encode inline summary: {err}")))
    }

    async fn save_inline(
        &self,
        request: SnapshotWriteRequest,
    ) -> Result<StoredSnapshotAttachment, ActivityError> {
        let (size, details) = prepare_attachment_fields(&request)?;
        let (mut tx, _) = self.primary.begin(Lane::Write).await?;
        let attachment_id = upsert_attachment_in_tx(&mut tx, &request, None, size, details).await?;
        tx.commit().await?;
        Ok(StoredSnapshotAttachment {
            attachment_id,
            filename: request.filename,
            bytes: request.bytes.len(),
            sha256: request.sha256,
        })
    }
}

impl SnapshotAttachmentStore for PgDetailsSnapshotStore {
    fn load_snapshot<'a>(
        &'a self,
        project_id: &'a str,
        task_id: &'a str,
        attachment_id: &'a str,
    ) -> SnapshotFuture<'a, Result<Option<Vec<u8>>, ActivityError>> {
        Box::pin(self.load_inline((project_id, task_id, attachment_id)))
    }

    fn save_snapshot<'a>(
        &'a self,
        request: SnapshotWriteRequest,
    ) -> SnapshotFuture<'a, Result<StoredSnapshotAttachment, ActivityError>> {
        Box::pin(self.save_inline(request))
    }
}

pub(super) fn prepare_attachment_fields(
    request: &SnapshotWriteRequest,
) -> Result<(i64, Value), ActivityError> {
    let parsed = parse_prior_snapshot(&request.bytes).unwrap_or_default();
    let summary = bound_summary(parsed);
    let size = i64::try_from(request.bytes.len())
        .map_err(|_| ActivityError::InvalidInput("snapshot size exceeds i64".to_owned()))?;
    let details = json!({
        "is_external_snapshot": true,
        "content_type": "application/json",
        "origin": "integration_activity",
        "author": format!("service:integration-{}", request.provider_id),
        "external_item_id": request.external_item_id,
        "external_key": request.external_key,
        "inline_snapshot_summary": summary,
    });
    Ok((size, details))
}

pub(super) async fn upsert_attachment_in_tx(
    db: &mut PgConnection,
    request: &SnapshotWriteRequest,
    forced_id: Option<&str>,
    size: i64,
    details: Value,
) -> Result<String, ActivityError> {
    let update_id = forced_id.or(request.existing_attachment_id.as_deref());
    if let Some(existing_id) = update_id {
        let updated: Option<String> = sqlx::query_scalar(UPDATE_INLINE_SNAPSHOT_SQL)
            .bind(&request.project_id)
            .bind(existing_id)
            .bind(&request.task_id)
            .bind(&request.filename)
            .bind(request.sha256.as_slice())
            .bind(size)
            .bind(&details)
            .fetch_optional(&mut *db)
            .await?;
        if let Some(id) = updated {
            return Ok(id);
        }
    }
    let attachment_id = forced_id
        .map(str::to_owned)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    sqlx::query(SAVE_INLINE_SNAPSHOT_SQL)
        .bind(&request.project_id)
        .bind(&request.task_id)
        .bind(&attachment_id)
        .bind(&request.filename)
        .bind(request.sha256.as_slice())
        .bind(size)
        .bind(details)
        .execute(db)
        .await?;
    Ok(attachment_id)
}

fn bound_summary(mut summary: PriorExternalSnapshot) -> PriorExternalSnapshot {
    if summary.labels.len() > MAX_INLINE_LABELS {
        summary.labels.truncate(MAX_INLINE_LABELS);
    }
    if summary.comment_ids.len() > MAX_INLINE_COMMENT_IDS {
        let keep: BTreeSet<String> = summary
            .comment_ids
            .into_iter()
            .rev()
            .take(MAX_INLINE_COMMENT_IDS)
            .collect();
        summary.comment_ids = keep;
    }
    summary
}
