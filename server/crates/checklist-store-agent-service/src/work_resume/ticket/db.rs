//! Indexed PostgreSQL loaders for ticket `work_resume` (CL-645).

use super::super::state::AttemptSnapshot;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_projects::checkpoint::{load_latest_checkpoint_record, strip_credentials};
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(super) struct TicketRow {
    pub id: String,
    pub key: String,
    pub title: String,
    kind: Option<String>,
    priority: Option<String>,
    pub readiness: String,
    pub revision: i64,
    pub acceptance_revision: i64,
    pub archived: bool,
    pub trashed: bool,
    pub assigned_owner: bool,
    pub disposition: String,
    pub status_name: String,
    pub status_category: String,
    pub epic_id: Option<String>,
    pub epic_key: Option<String>,
    pub active_attempt_id: Option<String>,
    pub current_manifest_id: Option<String>,
    pub tag_ids: Value,
}

impl TicketRow {
    pub(super) fn kind(&self) -> &str {
        self.kind.as_deref().unwrap_or("work")
    }

    pub(super) fn priority(&self) -> &str {
        self.priority.as_deref().unwrap_or("normal")
    }
}

#[derive(sqlx::FromRow)]
struct AttemptRow {
    id: String,
    revision: i64,
    phase: String,
    state: String,
    session_id: Option<String>,
    principal: Option<String>,
    handler_display: Option<String>,
    generation: Option<i64>,
    incarnation: Option<uuid::Uuid>,
    authority_epoch: Option<i64>,
    policy_revision: Option<i64>,
    started_at: Option<String>,
    ended_at: Option<String>,
    details: Value,
}

impl From<AttemptRow> for AttemptSnapshot {
    fn from(r: AttemptRow) -> Self {
        Self {
            id: r.id,
            revision: r.revision,
            phase: r.phase,
            state: r.state,
            session_id: r.session_id,
            principal: r.principal,
            handler_display: r.handler_display,
            generation: r.generation,
            incarnation: r.incarnation,
            authority_epoch: r.authority_epoch,
            policy_revision: r.policy_revision,
            started_at: r.started_at,
            ended_at: r.ended_at,
            details: r.details,
        }
    }
}

pub(super) async fn load_ticket(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<TicketRow, ReadError> {
    sqlx::query_as(
        "SELECT t.id::text AS id, t.key, t.title, t.kind, t.priority, t.readiness,
                t.revision::bigint AS revision, COALESCE((t.details->>'acceptance_revision')::bigint, 1) AS acceptance_revision,
                t.archived, t.trashed,
                (t.assigned_owner OR COALESCE(t.details->'planned_assignee' = '\"human\"'::jsonb, false) OR COALESCE(t.details->'planned_assignee'->>'kind' = 'human', false)) AS assigned_owner,
                COALESCE(t.details->>'disposition', 'open') AS disposition,
                s.name AS status_name, s.category AS status_category,
                t.epic_id::text AS epic_id, e.key AS epic_key,
                t.active_attempt_id::text AS active_attempt_id,
                t.current_manifest_id::text AS current_manifest_id,
                COALESCE((SELECT jsonb_agg(tt.tag_id ORDER BY tt.tag_id)
                          FROM checklist.ticket_tags tt
                          WHERE tt.project_id=t.project_id AND tt.ticket_id=t.id), '[]'::jsonb) AS tag_ids
         FROM checklist.tickets t
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         LEFT JOIN checklist.epics e ON e.project_id=t.project_id AND e.id=t.epic_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(db)
    .await?
    .ok_or_else(|| Error::NotFound.into())
}

pub(super) async fn load_attempts(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Vec<AttemptSnapshot>, ReadError> {
    let rows: Vec<AttemptRow> = sqlx::query_as(
        "SELECT a.id::text AS id, a.revision::bigint AS revision, a.phase, a.state,
                a.session_id::text AS session_id, a.principal::text AS principal,
                s.details->>'label' AS handler_display,
                a.authorization_generation::bigint AS generation,
                a.authority_incarnation AS incarnation,
                a.authority_epoch::bigint AS authority_epoch,
                a.policy_revision::bigint AS policy_revision,
                to_char(a.started_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS started_at,
                to_char(a.ended_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"') AS ended_at,
                a.details
         FROM checklist.attempts a
         LEFT JOIN checklist.sessions s ON s.id=a.session_id
         WHERE a.project_id=$1 AND a.task_id=$2 AND a.parent_attempt_id IS NULL
         ORDER BY a.started_at DESC NULLS LAST, a.id DESC
         LIMIT 10",
    )
    .bind(project)
    .bind(task)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().map(Into::into).collect())
}

pub(super) async fn load_scope(
    db: &mut PgConnection,
    project: &str,
    attempt: Option<&AttemptSnapshot>,
) -> Result<Value, ReadError> {
    let Some(a) = attempt else {
        return Ok(
            json!({"file_scopes": [], "lane_scopes": [], "workspace_id": null, "workspace_revision": null, "execution_domain": null, "installation": null}),
        );
    };
    type ScopeRow = (Option<String>, Option<String>, String, Option<String>, Option<i32>);
    let rows: Vec<ScopeRow> = sqlx::query_as(
        "SELECT canonical_path, declared_path, permission, lane_id, units
             FROM checklist.reservations
             WHERE project_id=$1 AND attempt_id=$2 AND released_at IS NULL
             ORDER BY ordinal
             LIMIT 100",
    )
    .bind(project)
    .bind(&a.id)
    .fetch_all(db)
    .await?;
    let (mut files, mut lanes) = (Vec::new(), Vec::new());
    for (canon, declared, perm, lane, units) in rows {
        if perm == "reserve" {
            lanes.push(json!({"lane_id": lane, "units": units}));
        } else {
            files.push(json!({"path": canon, "declared_path": declared, "access": perm}));
        }
    }
    Ok(json!({
        "file_scopes": files,
        "lane_scopes": lanes,
        "workspace_id": a.details["workspace_id"],
        "workspace_revision": a.details["workspace_revision"],
        "execution_domain": a.details["execution_domain"],
        "installation": a.details["installation"]
    }))
}

pub(super) async fn load_latest_checkpoint(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<Value>, ReadError> {
    let row = load_latest_checkpoint_record(db, project, task).await?;
    Ok(row.map(|(id, created_at, parent_id, mut details)| {
        strip_credentials(&mut details);
        json!({
            "checkpoint_id": id,
            "created_at": created_at,
            "attempt_id": details["attempt_id"].as_str().or(parent_id.as_deref()),
            "attempt_revision": details["attempt_revision"],
            "policy_revision": details["policy_revision"],
            "progress": details["progress"],
            "next_step": details["next_step"],
            "next_responsible_role": details["next_responsible_role"],
            "remaining_steps": details.get("remaining_steps").cloned().unwrap_or_else(|| json!([])),
            "open_issues": details.get("open_issues").cloned().unwrap_or_else(|| json!([])),
            "waits": details.get("waits").cloned().unwrap_or_else(|| json!([])),
            "waiting_for_resource": details["waiting_for_resource"],
            "evidence_refs": details.get("evidence_refs").cloned().unwrap_or_else(|| json!([])),
            "handoff": details["handoff"]
        })
    }))
}
