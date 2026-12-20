//! Indexed wait, planned-assignment, review, and suggestion queries for `my_work` (CL-643).

use super::attention_queries::QueueScope;
use super::queries::ProjectMeta;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

pub(super) async fn load_waits(
    db: &mut PgConnection,
    session_id: &str,
    project_ids: &[String],
    active_claims: &[Value],
    coordination_outgoing: &[Value],
) -> Result<Vec<Value>, ReadError> {
    let mut waits = Vec::new();
    for claim in active_claims {
        if let Some(resource) = claim["waiting_for_resource"]
            .as_str()
            .filter(|s| !s.is_empty())
        {
            waits.push(json!({
                "kind": "resource_wait", "project_id": claim["project_id"],
                "task_id": claim["task_id"], "key": claim["key"], "title": claim["title"],
                "label": resource, "responsible_role": "implementer",
                "reason": format!("Active claim is waiting on resource: {resource}"),
                "next_action": {"tool": "work_checkpoint", "kind": "command", "arguments": {"project_id": claim["project_id"], "attempt_id": claim["attempt_id"]}}
            }));
        }
    }
    push_coordination_waits(&mut waits, coordination_outgoing);
    if project_ids.is_empty() {
        return Ok(waits);
    }
    type PendingReqRow = (String, String, Option<String>, Option<String>, Option<String>, String);
    let req_rows: Vec<PendingReqRow> = sqlx::query_as(
        "SELECT r.project_id::text, r.id::text, r.task_id::text, t.key, t.title,
                    COALESCE(r.form->>'title', r.details->>'title', 'Pending request')
             FROM checklist.human_requests r
             LEFT JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
             WHERE r.project_id=ANY($1::text[]) AND r.requester_session_id=$2
               AND r.state='pending' AND r.blocking
             ORDER BY r.created_at ASC
             LIMIT 25",
    )
    .bind(project_ids)
    .bind(session_id)
    .fetch_all(db)
    .await?;
    for (project_id, request_id, task_id, key, title, label) in req_rows {
        waits.push(json!({
            "kind": "human_request", "project_id": project_id, "request_id": request_id,
            "task_id": task_id, "key": key, "title": title.unwrap_or_else(|| label.clone()),
            "label": label, "responsible_role": "owner",
            "reason": "Waiting on an unanswered blocking owner request.",
            "next_action": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": project_id}}
        }));
    }
    Ok(waits)
}

fn push_coordination_waits(waits: &mut Vec<Value>, coordination_outgoing: &[Value]) {
    for cw in coordination_outgoing {
        waits.push(json!({
            "kind": "coordination_wait", "wait_id": cw["id"],
            "project_id": cw["project_id"], "task_id": cw["waiter"]["task_id"],
            "key": cw["waiter"]["key"], "title": cw["waiter"]["title"],
            "target": cw["target"], "release_event": cw["release_event"],
            "release_condition_met": cw["release_condition_met"],
            "responsible_role": cw["responsible_party"]["role"].as_str().unwrap_or("coordinator"),
            "responsible_party": cw["responsible_party"], "reason": cw["reason"],
            "next_action": {"tool": "work_wait_list", "kind": "read", "arguments": {"project_id": cw["project_id"]}}
        }));
    }
}

macro_rules! prereqs_satisfied_sql {
    () => {
        "NOT EXISTS (SELECT 1 FROM checklist.relations r
         LEFT JOIN checklist.tickets p ON p.project_id=r.project_id AND p.id=r.target_task_id AND r.state<>'unresolved'
         LEFT JOIN checklist.statuses ps ON ps.project_id=p.project_id AND ps.id=p.status_id
         WHERE r.project_id=t.project_id AND r.source_task_id=t.id
           AND r.relation='depends_on' AND r.state<>'removed' AND COALESCE(r.required,true)
           AND (p.id IS NULL OR p.purged OR p.trashed OR COALESCE(p.details->>'disposition','open')='superseded' OR COALESCE(ps.category,'')<>'done'))"
    };
}

type PlannedRow = (String, String, String, String, Option<String>, i64, String, bool);

pub(super) async fn load_planned_assignments(db: &mut PgConnection, s: QueueScope<'_>, projects: &BTreeMap<String, ProjectMeta>) -> Result<Vec<Value>, ReadError> {
    if s.project_ids.is_empty() { return Ok(Vec::new()); }
    let rows: Vec<PlannedRow> = sqlx::query_as(concat!(
        "SELECT t.project_id::text, t.id::text, t.key, t.title, t.priority, t.revision::bigint,
                t.readiness, ",
        prereqs_satisfied_sql!(),
        " FROM checklist.tickets t
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=ANY($1::text[]) AND t.assigned_session_id=$2
           AND NOT t.purged AND NOT t.trashed AND NOT t.archived
           AND COALESCE(t.details->>'disposition','open')<>'superseded'
           AND s.category='queued'
           AND NOT EXISTS (SELECT 1 FROM checklist.attempts a
                           WHERE a.project_id=t.project_id AND a.task_id=t.id AND a.state='active')
         ORDER BY CASE COALESCE(t.priority,'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                  WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END, t.storage_order
         LIMIT $3"
    ))
    .bind(s.project_ids).bind(s.session_id).bind(s.limit).fetch_all(db).await?;
    Ok(rows.into_iter().map(|row| format_planned(row, projects)).collect())
}

fn format_planned(
    (project_id, task_id, key, title, priority, rev, readiness, prereqs_ok): PlannedRow,
    projects: &BTreeMap<String, ProjectMeta>,
) -> Value {
    let policy_rev = projects.get(&project_id).map_or(1, |p| p.policy_revision);
    let priority = priority.as_deref().unwrap_or("normal");
    let ready = readiness == "ready" && prereqs_ok;
    let next_action = if ready {
        json!({"tool": "work_claim", "kind": "command", "arguments": {"project_id": project_id, "task_id": task_id, "expected_revision": rev, "phase": "implementation", "policy_revision": policy_rev}})
    } else {
        json!({"tool": "task_context", "kind": "read", "arguments": {"project_id": project_id, "task_id": task_id}})
    };
    json!({
        "claim_state": "planned_unclaimed", "project_id": project_id, "task_id": task_id,
        "key": key, "title": title, "task_revision": rev, "priority": priority,
        "readiness": readiness, "pickup_eligible": ready, "responsible_role": "implementer",
        "reason": if ready { "Planned for your session (not yet claimed)." } else { "Planned for your session; waiting on readiness or prerequisites." },
        "next_action": next_action
    })
}

pub(super) async fn load_eligible_reviews(db: &mut PgConnection, s: QueueScope<'_>, projects: &BTreeMap<String, ProjectMeta>) -> Result<Vec<Value>, ReadError> {
    if s.project_ids.is_empty() { return Ok(Vec::new()); }
    type ReviewQueueRow = (String, String, String, String, i64, Option<String>, String, String, String);
    let rows: Vec<ReviewQueueRow> = sqlx::query_as(
        "SELECT rr.project_id::text, t.id::text, t.key, t.title, t.revision::bigint,
                    t.priority, rr.id::text, rr.manifest_id::text, rr.gate
             FROM checklist.review_requests rr
             JOIN checklist.tickets t ON t.project_id=rr.project_id AND t.id=rr.task_id
             WHERE rr.project_id=ANY($1::text[]) AND rr.state='queued' AND rr.closed_at IS NULL
               AND rr.gate<>'human_approval' AND rr.manifest_id=t.current_manifest_id
               AND NOT t.purged AND NOT t.trashed AND NOT t.archived
               AND NOT EXISTS (SELECT 1 FROM checklist.attempts a
                               WHERE a.project_id=rr.project_id AND a.task_id=rr.task_id
                                 AND a.phase='review' AND a.state='active')
               AND NOT EXISTS (SELECT 1 FROM checklist.attempts c
                               WHERE c.project_id=rr.project_id AND c.task_id=rr.task_id
                                 AND c.session_id=$2 AND c.phase='implementation')
             ORDER BY CASE COALESCE(t.priority,'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                      WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END, rr.created_at ASC
             LIMIT $3",
    )
    .bind(s.project_ids).bind(s.session_id).bind(s.limit).fetch_all(db).await?;
    Ok(rows
        .into_iter()
        .map(|(project_id, task_id, key, title, rev, priority, req_id, manifest_id, gate)| {
            let policy_rev = projects.get(&project_id).map_or(1, |p| p.policy_revision);
            let priority = priority.as_deref().unwrap_or("normal");
            json!({
                "claim_state": "unclaimed_review", "project_id": project_id, "task_id": task_id,
                "key": key, "title": title, "task_revision": rev, "priority": priority,
                "review_request_id": req_id, "target_manifest_id": manifest_id, "gate": gate,
                "responsible_role": "reviewer",
                "reason": "Open independent review request eligible for claim.",
                "next_action": {"tool": "work_claim", "kind": "command", "arguments": {"project_id": project_id, "task_id": task_id, "expected_revision": rev, "phase": "review", "policy_revision": policy_rev, "review_request_id": req_id, "target_manifest_id": manifest_id, "gate": gate}}
            })
        })
        .collect())
}

pub(super) async fn load_eligible_suggestions(
    db: &mut PgConnection,
    s: QueueScope<'_>,
    projects: &BTreeMap<String, ProjectMeta>,
    offset: i64,
) -> Result<(Vec<Value>, bool), ReadError> {
    if s.project_ids.is_empty() {
        return Ok((Vec::new(), false));
    }
    let rows: Vec<(String, String, String, String, Option<String>, i64)> = sqlx::query_as(concat!(
        "SELECT t.project_id::text, t.id::text, t.key, t.title, t.priority, t.revision::bigint
         FROM checklist.tickets t
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=ANY($1::text[]) AND NOT t.purged AND NOT t.trashed AND NOT t.archived
           AND t.readiness='ready' AND s.category='queued' AND NOT t.assigned_owner
           AND t.details->'planned_assignee' IS DISTINCT FROM '\"human\"'::jsonb
           AND t.details->'planned_assignee'->>'kind' IS DISTINCT FROM 'human'
           AND COALESCE(t.details->>'disposition','open')<>'superseded'
           AND t.assigned_session_id IS DISTINCT FROM $2
           AND NOT EXISTS (SELECT 1 FROM checklist.attempts a
                           WHERE a.project_id=t.project_id AND a.task_id=t.id AND a.state='active')
           AND ",
        prereqs_satisfied_sql!(),
        " ORDER BY CASE COALESCE(t.priority,'normal') WHEN 'urgent' THEN 0 WHEN 'high' THEN 1
                   WHEN 'normal' THEN 2 WHEN 'low' THEN 3 ELSE 4 END, t.storage_order
          OFFSET $3 LIMIT $4"
    ))
    .bind(s.project_ids)
    .bind(s.session_id)
    .bind(offset)
    .bind(s.limit + 1)
    .fetch_all(db)
    .await?;
    let has_more = rows.len() as i64 > s.limit;
    let items = rows
        .into_iter()
        .take(s.limit as usize)
        .map(|(project_id, task_id, key, title, priority, rev)| {
            let policy_rev = projects.get(&project_id).map_or(1, |p| p.policy_revision);
            let priority = priority.as_deref().unwrap_or("normal");
            json!({
                "claim_state": "unclaimed_suggestion", "project_id": project_id,
                "task_id": task_id, "key": key, "title": title, "task_revision": rev,
                "priority": priority, "progress": "", "responsible_role": "implementer",
                "reason": "Ready queued ticket with all required prerequisites satisfied.",
                "next_action": {"tool": "work_claim", "kind": "command", "arguments": {"project_id": project_id, "task_id": task_id, "expected_revision": rev, "phase": "implementation", "policy_revision": policy_rev}}
            })
        })
        .collect();
    Ok((items, has_more))
}
