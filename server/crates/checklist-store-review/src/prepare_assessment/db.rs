//! Static indexed PostgreSQL reads for `review_prepare_assessment` (CL-659).

use checklist_store_projects::Fault;
use serde_json::Value;
use sqlx::PgConnection;

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct ReviewRequestRow {
    pub(super) id: String,
    pub(super) task_id: String,
    pub(super) manifest_id: String,
    pub(super) gate: String,
    pub(super) state: String,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct ImageAttachmentRow {
    pub(super) id: String,
    pub(super) artifact_id: Option<String>,
    pub(super) name: String,
    pub(super) sha256: Option<String>,
    pub(super) details: Value,
}

pub(super) async fn load_review_request(
    db: &mut PgConnection,
    project: &str,
    request_id: &str,
) -> Result<ReviewRequestRow, Fault> {
    sqlx::query_as(
        "SELECT id::text, task_id::text, manifest_id::text, gate, state
         FROM checklist.review_requests
         WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(request_id)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))
}

pub(super) async fn load_artifact_attachments(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    artifact_ids: &[String],
) -> Result<Vec<ImageAttachmentRow>, Fault> {
    if artifact_ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(
        "SELECT id::text, artifact_id::text, name, encode(sha256, 'hex') AS sha256, details
         FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2
           AND mode='managed' AND availability='available' AND NOT unlinked
           AND (id=ANY($3::text[]) OR artifact_id=ANY($3::text[]))",
    )
    .bind(project)
    .bind(task)
    .bind(artifact_ids)
    .fetch_all(db)
    .await?)
}
