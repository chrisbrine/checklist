//! Indexed PostgreSQL fact loaders for `work_handoff_prepare` (CL-656).

use super::db_triage::{load_handoff_offers, load_takeovers, load_ticket_triage};
use checklist_store_projects::{
    ReadError,
    checkpoint::{load_latest_checkpoint_record, load_open_directions},
    context::{applicable_decisions, array, pins},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) struct TargetSessionInfo {
    pub session_id: String,
    pub provider: String,
    pub state: String,
    pub ended: bool,
    pub grant_active: bool,
    pub authorization_generation: i64,
    pub workspace_id: Option<String>,
    pub actor_display: Option<String>,
}

#[derive(sqlx::FromRow)]
pub(super) struct TicketRow {
    pub id: String,
    pub key: String,
    pub title: String,
    pub revision: i64,
    pub kind: String,
    pub status_name: String,
    pub status_category: String,
    pub active_attempt_id: Option<String>,
    pub current_manifest_id: Option<String>,
    pub assigned_owner: bool,
    pub assigned_session_id: Option<String>,
    pub details: Value,
}

#[derive(sqlx::FromRow)]
pub(super) struct AttemptRow {
    pub id: String,
    pub revision: i64,
    pub phase: String,
    pub state: String,
    pub session_id: Option<String>,
    pub authorization_generation: Option<i64>,
    pub details: Value,
}

pub(super) struct TicketHandoffFacts {
    pub ticket: TicketRow,
    pub attempt: Option<AttemptRow>,
    pub latest_checkpoint: Option<(String, String, Option<String>, Value)>,
    pub pinned_decisions: Value,
    pub owner_directions: Vec<Value>,
    pub findings: Vec<Value>,
    pub held_files: Vec<Value>,
    pub held_lanes: Vec<Value>,
    pub attachments: Vec<Value>,
    pub dependent_tickets: Vec<Value>,
    pub unanswered_messages: Vec<Value>,
    pub pending_requests: Vec<Value>,
    pub handoffs: Vec<Value>,
    pub recent_takeovers: Vec<Value>,
    pub triage: Option<Value>,
    pub policy: Value,
}

pub(super) struct TriageHandoffFacts {
    pub triage: Value,
    pub orchestration: Option<Value>,
    pub members: Vec<Value>,
    pub decisions: Value,
    pub open_directions: Vec<Value>,
    pub unanswered_messages: Vec<Value>,
    pub pending_handoffs: Vec<Value>,
    pub policy: Value,
}

pub(super) async fn load_target_session(
    db: &mut PgConnection,
    project: &str,
    session_id: &str,
) -> Result<TargetSessionInfo, ReadError> {
    let Some(r) = checklist_store_projects::checkpoint::load_project_session(db, project, session_id).await? else {
        return Err(ReadError::Rule("NOT_FOUND", json!({"field": "target_session_id"})));
    };
    Ok(TargetSessionInfo {
        session_id: r.session_id,
        provider: r.provider,
        state: r.state,
        ended: r.ended,
        grant_active: r.grant_active,
        authorization_generation: r.authorization_generation,
        workspace_id: r.workspace_id,
        actor_display: r.actor_display,
    })
}

pub(super) async fn load_ticket_facts(
    db: &mut PgConnection, project: &str, task_id: &str, settings: &Value, caller: (bool, &str),
) -> Result<TicketHandoffFacts, ReadError> {
    let ticket: TicketRow = sqlx::query_as(
        "SELECT t.id::text, t.key, t.title, t.revision::bigint, COALESCE(t.kind,'work') AS kind,
                s.name AS status_name, s.category AS status_category,
                t.active_attempt_id::text, t.current_manifest_id::text,
                t.assigned_owner, t.assigned_session_id::text, t.details
         FROM checklist.tickets t
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged AND NOT t.trashed",
    ).bind(project).bind(task_id).fetch_optional(&mut *db).await?
    .ok_or_else(|| ReadError::Rule("NOT_FOUND", json!({"field": "task_id"})))?;
    let attempt = match ticket.active_attempt_id.as_deref() {
        Some(aid) => load_attempt(db, project, aid).await?,
        None => None,
    };
    load_ticket_details(db, (project, task_id), settings, (ticket, attempt), caller).await
}

async fn load_ticket_details(
    db: &mut PgConnection, (project, task_id): (&str, &str), settings: &Value,
    (ticket, attempt): (TicketRow, Option<AttemptRow>), caller: (bool, &str),
) -> Result<TicketHandoffFacts, ReadError> {
    let latest_checkpoint = load_latest_checkpoint_record(db, project, task_id).await?;
    let tags = array(&ticket.details, "tag_ids").unwrap_or(&[]);
    let pinned_decisions = json!(applicable_decisions(pins(settings)?, &ticket.kind, tags)?);
    let (owner_directions, findings, held_files, held_lanes, attachments) =
        load_ticket_artifacts_and_state(db, project, task_id, attempt.as_ref()).await?;
    let (dependent_tickets, unanswered_messages, pending_requests, handoffs, recent_takeovers, triage) =
        load_ticket_coordination(db, project, task_id, attempt.as_ref(), caller).await?;
    let policy = checklist_store_projects::effective_policy(&settings["policy"], &ticket.kind);
    Ok(TicketHandoffFacts {
        ticket, attempt, latest_checkpoint, pinned_decisions, owner_directions, findings,
        held_files, held_lanes, attachments, dependent_tickets, unanswered_messages,
        pending_requests, handoffs, recent_takeovers, triage, policy,
    })
}

type TicketStateTuple = (Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>);
type TicketCoordTuple = (Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>, Vec<Value>, Option<Value>);

async fn load_ticket_artifacts_and_state(
    db: &mut PgConnection, project: &str, task_id: &str, attempt: Option<&AttemptRow>,
) -> Result<TicketStateTuple, ReadError> {
    let owner_directions = load_open_directions(db, project, task_id).await?;
    let findings = load_open_findings(db, project, task_id).await?;
    let (held_files, held_lanes) = match attempt {
        Some(a) => load_held_reservations(db, project, &a.id).await?,
        None => (Vec::new(), Vec::new()),
    };
    let attachments = load_attachments(db, project, task_id).await?;
    Ok((owner_directions, findings, held_files, held_lanes, attachments))
}

async fn load_ticket_coordination(
    db: &mut PgConnection, project: &str, task_id: &str, attempt: Option<&AttemptRow>, caller: (bool, &str),
) -> Result<TicketCoordTuple, ReadError> {
    let dependent_tickets = load_dependents(db, project, task_id).await?;
    let unanswered_messages = load_unanswered_messages(db, project, task_id, caller).await?;
    let pending_requests = load_pending_requests(db, project, task_id).await?;
    let handoffs = load_handoff_offers(db, project, task_id, attempt).await?;
    let recent_takeovers = load_takeovers(db, project, task_id).await?;
    let triage = load_ticket_triage(db, project, task_id).await?;
    Ok((dependent_tickets, unanswered_messages, pending_requests, handoffs, recent_takeovers, triage))
}

async fn load_attempt(db: &mut PgConnection, project: &str, attempt_id: &str) -> Result<Option<AttemptRow>, ReadError> {
    Ok(sqlx::query_as(
        "SELECT id::text, revision::bigint, phase, state, session_id::text,
                authorization_generation::bigint, details
         FROM checklist.attempts WHERE project_id=$1 AND id=$2",
    ).bind(project).bind(attempt_id).fetch_optional(db).await?)
}

async fn load_open_findings(db: &mut PgConnection, project: &str, task_id: &str) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<(String, String, String, Value)> = sqlx::query_as(
        "SELECT id::text, gate, severity, details FROM checklist.findings
         WHERE project_id=$1 AND task_id=$2 AND state='open'
         ORDER BY created_at ASC, id ASC LIMIT 50",
    ).bind(project).bind(task_id).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(id, gate, severity, d)| {
        json!({"finding_id": id, "gate": gate, "severity": severity, "summary": d["description"].as_str().or(d["summary"].as_str()).or(d["title"].as_str()).or(d["message"].as_str())})
    }).collect())
}

async fn load_held_reservations(db: &mut PgConnection, project: &str, attempt_id: &str) -> Result<(Vec<Value>, Vec<Value>), ReadError> {
    type Row = (String, String, Option<String>, Option<String>, Option<String>, Option<i32>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT scope_kind, permission, canonical_path, declared_path, lane_id, units
         FROM checklist.reservations WHERE project_id=$1 AND attempt_id=$2 AND released_at IS NULL
         ORDER BY ordinal ASC",
    ).bind(project).bind(attempt_id).fetch_all(db).await?;
    let (mut files, mut lanes) = (Vec::new(), Vec::new());
    for (kind, perm, canonical, declared, lane_id, units) in rows {
        if kind == "file" { files.push(json!({"path": canonical, "declared_path": declared, "access": perm})); }
        else if kind == "lane" { lanes.push(json!({"lane_id": lane_id, "units": units})); }
    }
    Ok((files, lanes))
}

async fn load_attachments(db: &mut PgConnection, project: &str, task_id: &str) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<(String, String, String, Option<String>)> = sqlx::query_as(
        "SELECT id::text, name, availability, encode(sha256, 'hex') FROM checklist.attachments
         WHERE project_id=$1 AND task_id=$2 AND NOT unlinked ORDER BY created_at DESC NULLS LAST, id DESC LIMIT 30",
    ).bind(project).bind(task_id).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(id, name, avail, sha)| json!({"kind": "attachment", "attachment_id": id, "name": name, "availability": avail, "sha256": sha})).collect())
}

async fn load_dependents(db: &mut PgConnection, project: &str, task_id: &str) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<(String, String, String, bool, String)> = sqlx::query_as(
        "SELECT t.id::text, t.key, t.title, COALESCE(r.required, true), s.category
         FROM checklist.relations r
         JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.source_task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE r.project_id=$1 AND r.target_task_id=$2 AND r.relation='depends_on'
           AND r.state='active' AND NOT t.purged AND s.category NOT IN ('done','canceled')
         ORDER BY t.key ASC LIMIT 30",
    ).bind(project).bind(task_id).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(id, key, title, required, cat)| json!({"task_id": id, "key": key, "title": title, "required": required, "status_category": cat})).collect())
}

async fn load_unanswered_messages(
    db: &mut PgConnection, project: &str, task_id: &str, (caller_owner, caller_session): (bool, &str),
) -> Result<Vec<Value>, ReadError> {
    type Row = (String, String, Option<String>, String, Value, String, String);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT m.id::text, left(m.body, 300), m.details->'expected_response'->>'state',
                to_char(m.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                COALESCE(m.details->'expected_response', '{}'::jsonb),
                to_char((m.created_at - interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                to_char((m.created_at + interval '1 hour') AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM checklist.messages m
         WHERE m.project_id=$1 AND m.task_id=$2
           AND m.conversation_id IS NULL
           AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb, false)
           AND (m.details->'expected_response'->>'state' IN ('pending', 'partially_answered')
                OR EXISTS (SELECT 1 FROM checklist.deliveries d
                           WHERE d.project_id=m.project_id AND d.message_id=m.id
                             AND d.state='queued' AND d.acknowledged_at IS NULL))
         ORDER BY m.created_at DESC, m.id DESC LIMIT 20",
    ).bind(project).bind(task_id).fetch_all(&mut *db).await?;
    let windows: Vec<(String, String, String)> = rows.iter().map(|r| (r.0.clone(), r.5.clone(), r.6.clone())).collect();
    let hidden = checklist_store_projects::checkpoint::hidden_message_ids(db, project, caller_owner, caller_session, &windows).await?;
    Ok(rows.into_iter().filter(|r| !hidden.contains(&r.0)).map(|(id, excerpt, resp_state, at, exp, _, _)| json!({"message_id": id, "excerpt": excerpt, "expected_response_state": resp_state, "responsible_role": exp["responsible_role"], "created_at": at})).collect())
}

async fn load_pending_requests(db: &mut PgConnection, project: &str, task_id: &str) -> Result<Vec<Value>, ReadError> {
    let rows: Vec<(String, bool, String)> = sqlx::query_as(
        "SELECT id::text, blocking, COALESCE(form->>'title', details->>'title', 'Owner request')
         FROM checklist.human_requests WHERE project_id=$1 AND task_id=$2 AND state='pending'
         ORDER BY created_at ASC LIMIT 20",
    ).bind(project).bind(task_id).fetch_all(db).await?;
    Ok(rows.into_iter().map(|(id, blocking, title)| json!({"request_id": id, "blocking": blocking, "title": title})).collect())
}
