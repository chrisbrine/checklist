//! Indexed PostgreSQL loaders for Triage `work_resume` (CL-645).

use super::super::ResumeCaller;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(super) struct TriageRow {
    pub id: String,
    pub key: String,
    pub name: String,
    pub revision: i64,
    pub archived: bool,
    pub plan: bool,
    pub purpose: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(super) struct OrchRow {
    pub id: String,
    pub revision: i64,
    pub session_id: String,
    pub authorization_generation: i64,
    pub state: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub actor_display: Option<String>,
    pub progress: Option<String>,
    pub last_checkpoint: Option<String>,
    pub connection_current: bool,
}

#[derive(sqlx::FromRow)]
pub(super) struct MemberRow {
    pub task_id: String,
    pub key: String,
    pub title: String,
    pub revision: i64,
    pub status_category: String,
    pub readiness: String,
    pub active_attempt_id: Option<String>,
    pub holder_session_id: Option<String>,
    pub waiting_for_resource: Option<String>,
    pub open_findings: i64,
    pub pending_requests: i64,
}

pub(super) async fn load_triage(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
) -> Result<TriageRow, ReadError> {
    sqlx::query_as(
        "SELECT id::text AS id, key, name, revision::bigint AS revision, archived,
                COALESCE((details->>'plan')::boolean, false) AS plan,
                details->>'purpose' AS purpose
         FROM checklist.triages
         WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(triage)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Error::NotFound.into())
}

pub(super) async fn load_orchestrations(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
) -> Result<Vec<OrchRow>, ReadError> {
    Ok(sqlx::query_as(
        "SELECT o.id::text AS id, o.revision::bigint AS revision, o.session_id::text AS session_id,
                o.authorization_generation::bigint AS authorization_generation, o.state,
                to_char(o.started_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS started_at,
                to_char(o.ended_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS ended_at,
                COALESCE(o.details->>'actor_display', s.details->>'label') AS actor_display,
                o.details->>'progress' AS progress,
                o.details->>'last_checkpoint' AS last_checkpoint,
                COALESCE(o.ended_at IS NULL AND o.state='active' AND s.state IN ('active','connected')
                  AND s.ended_at IS NULL AND s.authorization_generation=o.authorization_generation
                  AND COALESCE(o.details->'binding_generation', to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
                  AND sp.status='active' AND g.revoked_at IS NULL AND g.issuer_id IS NOT NULL, false) AS connection_current
         FROM checklist.triage_orchestrations o
         JOIN checklist.sessions s ON s.id=o.session_id
         LEFT JOIN checklist.session_projects sp ON sp.project_id=o.project_id AND sp.session_id=o.session_id
         LEFT JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=o.session_id
         WHERE o.project_id=$1 AND o.triage_id=$2
         ORDER BY (o.ended_at IS NULL) DESC, o.started_at DESC NULLS LAST, o.id DESC
         LIMIT 5",
    )
    .bind(project)
    .bind(triage)
    .fetch_all(db)
    .await?)
}

pub(super) async fn load_members(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
) -> Result<Vec<MemberRow>, ReadError> {
    Ok(sqlx::query_as(
        "SELECT t.id::text AS task_id, t.key, t.title, t.revision::bigint AS revision,
                s.category AS status_category, t.readiness,
                a.id::text AS active_attempt_id, a.session_id::text AS holder_session_id,
                a.details->>'waiting_for_resource' AS waiting_for_resource,
                (SELECT count(*)::bigint FROM checklist.findings f
                 WHERE f.project_id=t.project_id AND f.task_id=t.id AND f.state='open') AS open_findings,
                (SELECT count(*)::bigint FROM checklist.human_requests r
                 WHERE r.project_id=t.project_id AND r.task_id=t.id AND r.state='pending') AS pending_requests
         FROM checklist.triage_memberships m
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         LEFT JOIN checklist.attempts a
           ON a.project_id=t.project_id AND a.task_id=t.id AND a.state='active' AND a.parent_attempt_id IS NULL
         WHERE m.project_id=$1 AND m.triage_id=$2 AND m.exited_at IS NULL AND NOT t.purged
         ORDER BY m.joined_at ASC, t.key ASC
         LIMIT 100",
    )
    .bind(project)
    .bind(triage)
    .fetch_all(db)
    .await?)
}

pub(super) async fn load_triage_directions(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    task_ids: &[String],
) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<(String, Option<String>, String, String, String)> = sqlx::query_as(
        "SELECT m.id::text, m.task_id::text, m.kind, left(m.body, 500),
                to_char(m.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.messages m
         WHERE m.project_id=$1
           AND (m.triage_id=$2 OR m.task_id=ANY($3::text[]))
           AND m.origin='owner_verified' AND m.requires_action
           AND m.details->'retracted' IS DISTINCT FROM 'true'::jsonb
           AND (m.task_id IS NULL OR NOT EXISTS (
               SELECT 1 FROM checklist.direction_dispositions d
               WHERE d.project_id=m.project_id AND d.task_id=m.task_id AND d.direction_id=m.id
           ))
         ORDER BY m.created_at ASC, m.id ASC
         LIMIT 25",
    )
    .bind(project)
    .bind(triage)
    .bind(task_ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, task_id, kind, body, created_at)| {
            json!({"id": id, "task_id": task_id, "kind": kind, "body": body, "created_at": created_at})
        })
        .collect())
}

pub(super) async fn load_triage_notes(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    task_ids: &[String],
    caller: ResumeCaller<'_>,
) -> Result<Vec<Value>, ReadError> {
    if caller.owner {
        return Ok(Vec::new());
    }
    type TriageNoteRow = (String, String, Option<String>, String, String, bool, String, String);
    let rows: Vec<TriageNoteRow> = sqlx::query_as(
        "SELECT d.id::text, d.message_id::text, m.task_id::text, CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END, m.kind, m.requires_action, left(m.body, 400), to_char(d.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.deliveries d JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
         WHERE d.recipient_session_id=$1 AND d.recipient_generation=$2 AND d.project_id=$3 AND (m.triage_id=$4 OR m.task_id=ANY($5::text[])) AND d.state='queued' AND d.acknowledged_at IS NULL
         ORDER BY d.created_at ASC, d.id ASC LIMIT 25",
    )
    .bind(caller.session_id)
    .bind(caller.generation)
    .bind(project)
    .bind(triage)
    .bind(task_ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(did, mid, tid, origin, kind, req, excerpt, at)| {
            json!({"delivery_id": did, "message_id": mid, "task_id": tid, "origin": origin, "kind": kind, "requires_action": req, "excerpt": excerpt, "created_at": at})
        })
        .collect())
}

pub(super) async fn load_triage_evidence(
    db: &mut PgConnection,
    project: &str,
    task_ids: &[String],
) -> Result<Vec<Value>, ReadError> {
    if task_ids.is_empty() {
        return Ok(Vec::new());
    }
    type EvidenceRow = (String, Option<String>, String, String, Option<String>);
    let rows: Vec<EvidenceRow> = sqlx::query_as(
        "SELECT id::text, task_id::text, name, availability, encode(sha256, 'hex')
         FROM checklist.attachments
         WHERE project_id=$1 AND task_id=ANY($2::text[]) AND NOT unlinked
         ORDER BY created_at DESC NULLS LAST, id DESC
         LIMIT 30",
    )
    .bind(project)
    .bind(task_ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|(id, task_id, name, availability, sha256)| {
            json!({"kind": "attachment", "id": id, "task_id": task_id, "name": name, "availability": availability, "sha256": sha256})
        })
        .collect())
}
