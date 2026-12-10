//! Exact managed attachment lookups shared by evidence validators.
use crate::validation::exact_sha;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(Clone, Copy)]
pub struct AttachmentScope<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub write: bool,
}

#[derive(sqlx::FromRow)]
pub struct Attachment {
    pub details: Value,
}

#[derive(sqlx::FromRow)]
pub struct Publication {
    pub session: String,
    pub principal: String,
    pub description: Option<String>,
}

pub async fn original_publication(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    id: &str,
    sha: &Value,
) -> Result<Option<Publication>, Fault> {
    let hash = exact_sha(sha).map_err(Fault::code)?;
    Ok(
        sqlx::query_as(include_str!("original_attachment_publication.sql"))
            .bind(scope.project)
            .bind(scope.task)
            .bind(id)
            .bind(hash)
            .fetch_optional(db)
            .await?,
    )
}

pub async fn attachment(
    db: &mut PgConnection,
    scope: AttachmentScope<'_>,
    id: &str,
    sha: &Value,
) -> Result<Attachment, Fault> {
    let hash = exact_sha(sha).map_err(Fault::code)?;
    let objects_lock = if scope.write { " FOR SHARE OF o,r" } else { "" };
    let attachment_lock = if scope.write { " FOR SHARE OF a" } else { "" };
    let query = format!(
        "SELECT a.details FROM checklist.attachments a WHERE a.project_id=$1 AND a.task_id=$2 AND a.id=$3
          AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked AND encode(a.sha256,'hex')=$4
          AND EXISTS(SELECT 1 FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
              WHERE r.project_id=a.project_id AND r.ticket_id=a.task_id AND r.ref_kind='attachment'
                AND r.ref_id=a.id AND r.representation='original' AND r.active
                AND o.project_id=a.project_id AND o.ticket_id=a.task_id AND o.bucket_role='managed'
                AND o.state='available' AND o.sha256=a.sha256 AND o.size=a.size
                AND (a.details->>'review_object_id' IS NULL OR a.details->>'review_object_id'=o.id::text){objects_lock})
          {attachment_lock}",
    );
    sqlx::query_as(sqlx::AssertSqlSafe(query))
        .bind(scope.project)
        .bind(scope.task)
        .bind(id)
        .bind(hash)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| {
            Fault::stale_evidence(
                "attachment_unavailable",
                json!({"attachment_id":id,"sha256":hash,"state":"available"}),
                json!({"state":"managed_original_not_matched"}),
                "Use the current managed attachment from this ticket and its exact digest.",
            )
        })
}
