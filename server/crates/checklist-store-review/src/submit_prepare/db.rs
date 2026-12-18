//! Static indexed PostgreSQL reads for `work_submit_prepare` (CL-658).
mod history;
pub(crate) use history::{PriorManifestRow, PriorReviewRow, load_prior_manifests, load_prior_reviews};
#[cfg(test)]
pub(super) use history::{BlockingRequestRow, DescendantRow, SourceExecutionRow};
pub(super) use history::{BlockersData, CheckpointRow, load_attempt_checkpoint, load_blockers};

use crate::claim::{self, Binding};
use crate::evidence_attachment::{self, AttachmentScope};
use checklist_store_core::BROKER_PROJECT_BINDING;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Uuid};
use std::collections::BTreeMap;

pub(crate) const SOURCE_CAPTURE_FORMAT: &str = "checklist-source/1";

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct CaptureRow {
    pub(super) id: String, pub(super) parent_id: Option<String>, pub(super) state: Option<String>,
    pub(super) created_at: Option<String>, pub(super) details: Value,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct AttachmentRow {
    pub(super) id: String, pub(super) artifact_id: Option<String>, pub(super) name: String,
    pub(super) mode: String, pub(super) availability: String, pub(super) unlinked: bool,
    pub(super) sha256: Option<String>, pub(super) size: Option<i64>, pub(super) details: Value,
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub(super) struct ManagedOriginalRow {
    pub(super) ref_id: String, pub(super) object_id: Uuid, pub(super) sha256: String, pub(super) size: i64,
}

#[derive(Debug, Clone)]
pub(super) struct ReportProvenance {
    pub(super) independent: bool, pub(super) contributor_uploaded: bool,
    pub(super) session: String, pub(super) principal: String, pub(super) build_id: Option<String>,
}

pub(crate) async fn read_binding(db: &mut PgConnection, project: &str, session: &str) -> Result<Option<Binding>, Fault> {
    let query = format!(include_str!("../claim_binding.sql"), binding = BROKER_PROJECT_BINDING);
    Ok(sqlx::query_as(sqlx::AssertSqlSafe(query)).bind(project).bind(session).fetch_optional(db).await?)
}

pub(crate) async fn load_ticket(db: &mut PgConnection, project: &str, task: &str) -> Result<Value, Fault> {
    sqlx::query_scalar(
        "SELECT t.details || jsonb_strip_nulls(jsonb_build_object(
            'id', t.id, 'project_id', t.project_id, 'key', t.key, 'epic_id', t.epic_id,
            'status_id', t.status_id, 'title', t.title, 'brief', t.brief, 'kind', t.kind,
            'readiness', t.readiness, 'priority', t.priority, 'revision', t.revision,
            'archived', t.archived, 'trashed', t.trashed,
            'active_attempt_id', t.active_attempt_id, 'current_manifest_id', t.current_manifest_id,
            'assigned_owner', t.assigned_owner, 'status_name', s.name, 'status_category', s.category,
            'tag_ids', COALESCE((SELECT jsonb_agg(tt.tag_id ORDER BY tt.tag_id)
                FROM checklist.ticket_tags tt WHERE tt.project_id=t.project_id AND tt.ticket_id=t.id), '[]'::jsonb)
         )) || CASE WHEN t.purged THEN '{\"purged\":true}'::jsonb ELSE '{}'::jsonb END
         FROM checklist.tickets t
         LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND t.id=$2",
    ).bind(project).bind(task).fetch_optional(db).await?.ok_or_else(|| Fault::code("NOT_FOUND"))
}

pub(super) async fn load_source_selections(
    db: &mut PgConnection, project: &str, task: &str, attempt_override: Option<&str>,
) -> Result<Vec<(String, String, String)>, Fault> {
    Ok(sqlx::query_as(
        "SELECT w.task_id::text, w.parent_id::text, w.id::text
         FROM checklist.tickets t
         JOIN checklist.workflow_records w
           ON w.project_id=$1 AND w.family='source_capture' AND w.task_id=t.id
         WHERE t.project_id=$1 AND t.id=$2 AND w.state='verified' AND w.parent_id IS NOT NULL
           AND w.parent_id=COALESCE($3, t.active_attempt_id) AND w.details->>'format'=$4
         ORDER BY w.created_at DESC, w.id DESC LIMIT 20",
    ).bind(project).bind(task).bind(attempt_override).bind(SOURCE_CAPTURE_FORMAT).fetch_all(db).await?)
}

pub(super) async fn load_captures(db: &mut PgConnection, project: &str, task: &str) -> Result<Vec<CaptureRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text, parent_id::text, state,
                to_char(created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS created_at,
                details
         FROM checklist.workflow_records
         WHERE project_id=$1 AND family='source_capture' AND task_id=$2
         ORDER BY created_at DESC, id DESC LIMIT 25",
    ).bind(project).bind(task).fetch_all(db).await?)
}

pub(super) async fn load_capture_upload_revisions(
    db: &mut PgConnection, project: &str, task: &str, captures: &[CaptureRow],
) -> Result<BTreeMap<Uuid, Option<i64>>, Fault> {
    let ids: Vec<Uuid> = captures.iter()
        .filter_map(|row| row.details["archive_object_id"].as_str())
        .filter_map(|raw| Uuid::parse_str(raw).ok()).collect();
    if ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<(Uuid, Option<i64>)> = sqlx::query_as(
        "SELECT u.object_id, u.ticket_revision::bigint
         FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
         WHERE o.project_id=$1 AND o.ticket_id=$2 AND o.id=ANY($3::uuid[])
           AND u.state='published' AND u.previous_object_id IS NULL",
    ).bind(project).bind(task).bind(&ids).fetch_all(db).await?;
    Ok(rows.into_iter().collect())
}

pub(super) async fn load_attachments(db: &mut PgConnection, project: &str, task: &str) -> Result<Vec<AttachmentRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT id::text, artifact_id::text, name, mode, availability, unlinked,
                encode(sha256, 'hex') AS sha256, size::bigint, details
         FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2
         ORDER BY created_at DESC, id DESC LIMIT 200",
    ).bind(project).bind(task).fetch_all(db).await?)
}

pub(super) async fn load_managed_originals(
    db: &mut PgConnection, project: &str, task: &str, attachments: &[AttachmentRow],
) -> Result<BTreeMap<String, Vec<ManagedOriginalRow>>, Fault> {
    let ids: Vec<String> = attachments.iter()
        .filter(|a| a.mode == "managed" && !a.unlinked && a.availability == "available")
        .map(|a| a.id.clone()).collect();
    if ids.is_empty() { return Ok(BTreeMap::new()); }
    let rows: Vec<ManagedOriginalRow> = sqlx::query_as(
        "SELECT r.ref_id::text, o.id AS object_id, encode(o.sha256, 'hex') AS sha256, o.size::bigint
         FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
         WHERE r.project_id=$1 AND r.ref_kind='attachment' AND r.ref_id=ANY($2::text[])
           AND r.representation='original' AND r.active
           AND o.project_id=$1 AND o.ticket_id=$3 AND o.bucket_role='managed' AND o.state='available'",
    ).bind(project).bind(&ids).bind(task).fetch_all(db).await?;
    let mut grouped: BTreeMap<String, Vec<ManagedOriginalRow>> = BTreeMap::new();
    for row in rows { grouped.entry(row.ref_id.clone()).or_default().push(row); }
    Ok(grouped)
}

pub(super) async fn load_contributors(db: &mut PgConnection, project: &str, task: &str) -> Result<Vec<Value>, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT jsonb_strip_nulls(jsonb_build_object(
            'attempt_id', id, 'principal', principal, 'session_id', session_id,
            'session_authorization_generation', authorization_generation,
            'parent_attempt_id', parent_attempt_id,
            'installation', details->'installation', 'execution_domain', details->'execution_domain'
         ))
         FROM checklist.attempts
         WHERE project_id=$1 AND task_id=$2 AND phase='implementation'
         ORDER BY started_at NULLS FIRST, id LIMIT 200",
    ).bind(project).bind(task).fetch_all(db).await?)
}

pub(super) async fn load_report_provenance(
    db: &mut PgConnection, project: &str, task: &str, attachments: &[AttachmentRow], contributors: &[Value],
) -> Result<BTreeMap<String, ReportProvenance>, Fault> {
    let (scope, recorded, mut map) = (AttachmentScope { project, task, write: false }, json!(contributors), BTreeMap::new());
    for row in attachments {
        if row.mode != "managed" || row.unlinked || row.availability != "available" || row.details["origin"] != "worker" {
            continue;
        }
        let Some(sha) = row.sha256.as_deref() else { continue };
        if let Some(prov) = check_one_publication(db, scope, row, sha, &recorded).await? { map.insert(row.id.clone(), prov); }
    }
    Ok(map)
}

async fn check_one_publication(
    db: &mut PgConnection, scope: AttachmentScope<'_>, row: &AttachmentRow, sha: &str, recorded: &Value,
) -> Result<Option<ReportProvenance>, Fault> {
    let Some(pub_row) = evidence_attachment::original_publication(db, scope, &row.id, &json!(sha)).await? else { return Ok(None); };
    let is_contrib = claim::contributor(db, scope.project, None, &pub_row.principal, Some(&pub_row.session), recorded).await?;
    let binding = read_binding(db, scope.project, &pub_row.session).await?;
    let valid_binding = binding.as_ref().is_some_and(|b| b.principal == pub_row.principal);
    let build_id = super::extract_build_id(row, |candidate| pub_row.names_build(candidate));
    Ok(Some(ReportProvenance {
        independent: valid_binding && !is_contrib, contributor_uploaded: is_contrib,
        session: pub_row.session, principal: pub_row.principal, build_id,
    }))
}
