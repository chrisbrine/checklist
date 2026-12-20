//! Indexed attention queries (answered requests, blocked coworkers, returned reviews) for `my_work` (CL-643).

use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(Clone, Copy)]
pub(super) struct QueueScope<'a> {
    pub session_id: &'a str,
    pub project_ids: &'a [String],
    pub limit: i64,
}

type AnsweredRow = (String, String, Option<String>, Option<String>, Option<String>, String, String, String);
type CoworkerRow = (String, String, String, String, Option<String>, String, Option<String>, String);
type ReturnedRow = (String, String, String, String, Option<String>, i64, i64);

pub(super) async fn load_answered_requests(db: &mut PgConnection, s: QueueScope<'_>) -> Result<Vec<Value>, ReadError> {
    if s.project_ids.is_empty() { return Ok(Vec::new()); }
    let rows: Vec<AnsweredRow> = sqlx::query_as(
        "SELECT r.project_id::text, r.id::text, r.task_id::text, t.key, t.title,
                    COALESCE(r.form->>'title', r.details->>'title', 'Owner request'),
                    resp.id::text,
                    to_char(resp.created_at AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
             FROM checklist.human_requests r
             JOIN LATERAL (
                 SELECT id, created_at FROM checklist.request_responses rr
                 WHERE rr.project_id=r.project_id AND rr.request_id=r.id
                 ORDER BY rr.created_at DESC, rr.id DESC LIMIT 1
             ) resp ON true
             LEFT JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
             WHERE r.project_id=ANY($1::text[]) AND r.state='answered'
               AND (t.id IS NULL OR (NOT t.purged AND NOT t.trashed AND NOT t.archived AND t.closed_at IS NULL))
               AND (r.requester_session_id=$2
                    OR EXISTS (SELECT 1 FROM checklist.attempts a
                               WHERE a.project_id=r.project_id AND a.task_id=r.task_id
                                 AND a.session_id=$2 AND a.state='active'))
             ORDER BY resp.created_at DESC, r.id DESC
             LIMIT $3",
    )
    .bind(s.project_ids).bind(s.session_id).bind(s.limit).fetch_all(db).await?;
    Ok(rows.into_iter().map(format_answered).collect())
}

fn format_answered(
    (project_id, request_id, task_id, key, title, req_title, response_id, answered_at): AnsweredRow,
) -> Value {
    let next_action = task_id.as_deref().map_or_else(
        || json!({"tool": "session_inbox", "kind": "read", "arguments": {"project_id": project_id}}),
        |tid| json!({"tool": "task_context", "kind": "read", "arguments": {"project_id": project_id, "task_id": tid}}),
    );
    json!({
        "kind": "answered_request", "priority_rank": 2, "project_id": project_id,
        "request_id": request_id, "response_id": response_id, "answered_at": answered_at,
        "task_id": task_id, "key": key, "title": title.unwrap_or(req_title),
        "responsible_role": "implementer", "reason": "Owner answered a human request on your work.",
        "next_action": next_action
    })
}

pub(super) async fn load_blocked_coworkers(db: &mut PgConnection, s: QueueScope<'_>) -> Result<Vec<Value>, ReadError> {
    if s.project_ids.is_empty() { return Ok(Vec::new()); }
    let rows: Vec<CoworkerRow> = sqlx::query_as(
        "SELECT t.project_id::text, t.id::text, t.key, t.title, t.priority,
                g.key, a.details->>'waiting_for_resource', s.category
         FROM checklist.triage_orchestrations o
         JOIN checklist.triages g ON g.project_id=o.project_id AND g.id=o.triage_id
         JOIN checklist.triage_memberships m
           ON m.project_id=g.project_id AND m.triage_id=g.id AND m.exited_at IS NULL
         JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         LEFT JOIN checklist.attempts a
           ON a.project_id=t.project_id AND a.task_id=t.id AND a.state='active' AND a.parent_attempt_id IS NULL
         WHERE o.project_id=ANY($1::text[]) AND o.session_id=$2 AND o.ended_at IS NULL
           AND NOT t.purged AND NOT t.trashed AND NOT t.archived
           AND ((a.session_id IS NOT NULL AND a.session_id<>$2
                 AND a.details->>'waiting_for_resource' IS NOT NULL)
                OR s.category='blocked')
         ORDER BY CASE COALESCE(t.priority,'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                  WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END, t.key
         LIMIT $3",
    )
    .bind(s.project_ids).bind(s.session_id).bind(s.limit).fetch_all(db).await?;
    Ok(rows.into_iter().map(format_coworker).collect())
}

fn format_coworker(
    (project_id, task_id, key, title, priority, triage_key, waiting, status_cat): CoworkerRow,
) -> Value {
    let priority = priority.as_deref().unwrap_or("normal");
    let reason = match waiting.as_deref() {
        Some(resource) => format!("Coworker in {triage_key} is waiting for resource: {resource}"),
        None => format!("Ticket in {triage_key} is in status category {status_cat}."),
    };
    json!({
        "kind": "blocked_coworker", "priority_rank": 4, "project_id": project_id,
        "task_id": task_id, "key": key, "title": title, "priority": priority,
        "triage_key": triage_key, "waiting_for_resource": waiting,
        "responsible_role": "coordinator", "reason": reason,
        "next_action": {"tool": "task_context", "kind": "read", "arguments": {"project_id": project_id, "task_id": task_id}}
    })
}

pub(super) async fn load_returned_reviews(db: &mut PgConnection, s: QueueScope<'_>) -> Result<Vec<Value>, ReadError> {
    if s.project_ids.is_empty() { return Ok(Vec::new()); }
    let rows: Vec<ReturnedRow> = sqlx::query_as(
        "SELECT DISTINCT t.project_id::text, t.id::text, t.key, t.title, t.priority, t.revision::bigint,
                (SELECT count(*) FROM checklist.findings f
                 WHERE f.project_id=t.project_id AND f.task_id=t.id AND f.state='open')
         FROM checklist.tickets t
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=ANY($1::text[]) AND NOT t.purged AND NOT t.trashed AND NOT t.archived
           AND s.category IN ('queued','active','changes_requested')
           AND EXISTS (SELECT 1 FROM checklist.findings f
                       WHERE f.project_id=t.project_id AND f.task_id=t.id AND f.state='open')
           AND (EXISTS (SELECT 1 FROM checklist.attempts a
                        WHERE a.project_id=t.project_id AND a.task_id=t.id
                          AND a.session_id=$2 AND a.phase='implementation')
                OR EXISTS (SELECT 1 FROM checklist.triage_memberships m
                           JOIN checklist.triage_orchestrations o
                             ON o.project_id=m.project_id AND o.triage_id=m.triage_id AND o.ended_at IS NULL
                           WHERE m.project_id=t.project_id AND m.task_id=t.id
                             AND m.exited_at IS NULL AND o.session_id=$2))
         ORDER BY t.key
         LIMIT $3",
    )
    .bind(s.project_ids).bind(s.session_id).bind(s.limit).fetch_all(db).await?;
    Ok(rows.into_iter().map(format_returned).collect())
}

fn format_returned(
    (project_id, task_id, key, title, priority, revision, open_findings): ReturnedRow,
) -> Value {
    let priority = priority.as_deref().unwrap_or("normal");
    json!({
        "kind": "returned_review", "priority_rank": 3, "project_id": project_id,
        "task_id": task_id, "key": key, "title": title, "priority": priority,
        "task_revision": revision, "open_findings": open_findings,
        "responsible_role": "implementer",
        "reason": format!("Returned from review with {open_findings} open finding(s)."),
        "next_action": {"tool": "task_context", "kind": "read", "arguments": {"project_id": project_id, "task_id": task_id, "detail_level": "full"}}
    })
}
