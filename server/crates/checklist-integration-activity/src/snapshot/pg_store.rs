//! PostgreSQL-backed fallback `SnapshotAttachmentStore` storing bounded compact
//! snapshot summaries in `checklist.attachments.details["inline_snapshot_summary"]`
//! so activity tracking works cleanly even when Garage S3 is unconfigured (`CL-750`).

use std::collections::BTreeSet;
use std::sync::Arc;

use checklist_store_core::{Lane, Primary};
use serde_json::{Value, json};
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

const SAVE_INLINE_SNAPSHOT_SQL: &str = "INSERT INTO checklist.attachments (
         project_id, task_id, id, artifact_id, name, mode, availability,
         revision, sha256, size, details, created_at
     ) VALUES (
         $1, $2, $3, $3, $4, 'managed', 'available',
         1, $5, $6, $7, clock_timestamp()
     )";

/// PostgreSQL-backed fallback `SnapshotAttachmentStore` that persists compact
/// `PriorExternalSnapshot` summaries in `checklist.attachments.details` and inserts
/// a refreshed `external-snapshot.json` attachment row on every `save_snapshot`.
#[derive(Clone)]
pub struct PgDetailsSnapshotStore {
    primary: Arc<Primary>,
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
        let parsed = parse_prior_snapshot(&request.bytes).unwrap_or_default();
        let summary = bound_summary(parsed);
        let attachment_id = Uuid::new_v4().to_string();
        let byte_len = request.bytes.len();
        let size = i64::try_from(byte_len)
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
        let (mut tx, _) = self.primary.begin(Lane::Write).await?;
        sqlx::query(SAVE_INLINE_SNAPSHOT_SQL)
            .bind(&request.project_id)
            .bind(&request.task_id)
            .bind(&attachment_id)
            .bind(&request.filename)
            .bind(request.sha256.as_slice())
            .bind(size)
            .bind(details)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(StoredSnapshotAttachment {
            attachment_id,
            filename: request.filename,
            bytes: byte_len,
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
