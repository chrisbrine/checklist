//! Snapshot lookups for managed attachments and upload reservations.
use checklist_store_communication_service::communication::InspectedAttachment;
use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, sqlx::FromRow)]
pub struct ApprovalAttachment {
    pub project: String,
    pub task: String,
    pub attachment: String,
    pub bucket: String,
    pub key: String,
    pub size: i64,
    pub digest: Vec<u8>,
}

impl ApprovalAttachment {
    pub fn inspected(&self) -> InspectedAttachment<'_> {
        InspectedAttachment {
            project: &self.project,
            task: &self.task,
            attachment: &self.attachment,
            digest: &self.digest,
        }
    }
}

pub async fn upload_commit_capability(
    db: &mut PgConnection,
    project: &str,
    issuer: &str,
    upload: Uuid,
) -> Result<&'static str, Error> {
    let capability: Option<String> = sqlx::query_scalar(
        "SELECT u.capability FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
           JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=u.issuer_id
         WHERE u.id=$1 AND o.project_id=$2 AND u.issuer_id=$3 AND g.revoked_at IS NULL
           AND ((o.kind='project_import' AND u.capability='import_preview')
             OR (o.kind='project_icon' AND u.capability='project_icon_import'))",
    )
    .bind(upload)
    .bind(project)
    .bind(issuer)
    .fetch_optional(db)
    .await?;
    Ok(match capability.as_deref() {
        Some("import_preview") => "import_preview",
        Some("project_icon_import") => "project_icon_import",
        _ => "attachment_add",
    })
}

pub async fn approval_attachment(
    db: &mut PgConnection,
    project: &str,
    request: &str,
    revision: i64,
) -> Result<Option<ApprovalAttachment>, Error> {
    let candidate: Vec<ApprovalAttachment> = sqlx::query_as(
        "SELECT h.project_id::text AS project,h.task_id::text AS task,a.id::text AS attachment,
                o.bucket,o.object_key AS key,o.size::bigint,o.sha256::bytea AS digest
         FROM checklist.human_requests h
         JOIN checklist.attachments a ON (a.project_id,a.task_id,a.id)=
             (h.project_id,h.task_id,h.target_attachment_id)
         JOIN checklist.object_references r ON r.project_id=a.project_id AND r.ticket_id=a.task_id
             AND r.ref_id=a.id AND r.ref_kind='attachment' AND r.representation='original' AND r.active
         JOIN checklist.objects o ON o.id=r.object_id
         WHERE h.project_id=$1 AND h.id=$2 AND h.revision=$3
           AND a.mode='managed' AND a.availability='available' AND NOT a.unlinked
           AND o.project_id=h.project_id AND o.ticket_id=h.task_id
           AND o.state='available' AND o.bucket_role='managed' AND o.provider_version IS NULL
           AND (a.sha256,a.size)=(o.sha256,o.size) AND h.target_digest=o.sha256
         LIMIT 2",
    )
    .bind(project)
    .bind(request)
    .bind(revision)
    .fetch_all(db)
    .await?;
    let exact: Result<[ApprovalAttachment; 1], _> = candidate.try_into();
    Ok(match exact {
        Ok([candidate]) => Some(candidate),
        Err(_) => None,
    })
}
