//! Source metadata and live recipient resolution for `wait_notice_prepare` (CL-652).

use super::format::snapshot_digest;
use crate::routing::{self, RecipientCapability};
use checklist_domain::communication::Audience;
use checklist_store_projects::Fault;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

pub(super) struct SourceMeta {
    pub kind: &'static str,
    pub id: String,
    pub key: String,
    pub title: String,
    pub revision: i64,
    pub status_name: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct DestinationTarget {
    pub destination_key: String,
    pub destination_kind: String,
    pub waiting_task_id: Option<String>,
    pub waiting_task_key: Option<String>,
    pub waiting_task_title: Option<String>,
    pub exact_session_id: Option<String>,
    pub exact_session_generation: Option<i64>,
    pub wait_ids: Vec<String>,
    #[serde(default)]
    pub wait_state: BTreeMap<String, Value>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PlannedDestination {
    #[serde(flatten)]
    pub target: DestinationTarget,
    pub current_recipients: Vec<Value>,
    pub recipient_snapshot_digest: String,
    pub no_current_handler: bool,
    pub expected_delivery_status: String,
    pub next_allowed_step: Value,
    pub purpose: String,
    pub action_requested: String,
    pub related_task_ids: Vec<String>,
    pub body: String,
    pub dedup_key: String,
}

pub(super) struct ReadyDestination {
    pub waiting_task_key: Option<String>,
    pub waiting_task_title: Option<String>,
    pub recipients: Vec<Value>,
    pub snapshot_digest: String,
    pub no_current_handler: bool,
    pub expected_delivery_status: &'static str,
    pub next_allowed_step: Value,
}

pub(super) enum LiveDestination {
    Ready(ReadyDestination),
    Unresolved(Value),
}

pub(super) async fn load_source_meta(
    db: &mut PgConnection,
    project: &str,
    source_kind: &'static str,
    source_id: &str,
) -> Result<SourceMeta, Fault> {
    if source_kind == "ticket" {
        let row: Option<(String, String, String, i64, String)> = sqlx::query_as(
            "SELECT t.id::text, t.key, t.title, t.revision::bigint, s.name
             FROM checklist.tickets t
             JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
             WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged AND NOT t.trashed",
        ).bind(project).bind(source_id).fetch_optional(db).await?;
        let Some((id, key, title, revision, status_name)) = row else {
            return Err(Fault::Rule("NOT_FOUND", json!({"field": "source_task_id"})));
        };
        return Ok(SourceMeta { kind: "ticket", id, key, title, revision, status_name });
    }
    let row: Option<(String, String, String, i64, bool)> = sqlx::query_as(
        "SELECT id::text, key, name, revision::bigint, archived
         FROM checklist.triages WHERE project_id=$1 AND id=$2",
    ).bind(project).bind(source_id).fetch_optional(db).await?;
    let Some((id, key, title, revision, archived)) = row else {
        return Err(Fault::Rule("NOT_FOUND", json!({"field": "source_triage_id"})));
    };
    let status_name = if archived { "archived" } else { "active" }.to_owned();
    Ok(SourceMeta { kind: "triage", id, key, title, revision, status_name })
}

pub(super) async fn resolve_destination_live(
    db: &mut PgConnection,
    project: &str,
    sender_session: Option<&str>,
    target: &DestinationTarget,
) -> Result<LiveDestination, Fault> {
    if target.destination_kind == "exact_session" {
        return resolve_exact_session_live(db, project, target).await;
    }
    let Some(task_id) = target.waiting_task_id.as_deref() else {
        return Ok(LiveDestination::Unresolved(json!({
            "kind": "missing_waiting_ticket", "destination_key": target.destination_key,
            "wait_ids": target.wait_ids, "reason": "Wait has no waiting ticket."
        })));
    };
    resolve_ticket_destination_live(db, project, sender_session, task_id, &target.wait_ids, &target.destination_key).await
}

#[derive(sqlx::FromRow)]
struct TicketDestRow {
    key: String,
    title: String,
    revision: i64,
    category: String,
    readiness: String,
    trashed: bool,
    archived: bool,
    assigned_owner: bool,
    active_attempt_id: Option<String>,
    blocked_by_prereq_or_request: bool,
}

async fn fetch_ticket_dest(db: &mut PgConnection, project: &str, task_id: &str) -> Result<Option<TicketDestRow>, Fault> {
    Ok(sqlx::query_as(
        "SELECT t.key, t.title, t.revision::bigint, s.category, t.readiness,
                t.trashed, t.archived, t.assigned_owner, t.active_attempt_id::text,
                (EXISTS(SELECT 1 FROM checklist.human_requests r
                        WHERE r.project_id=t.project_id AND r.task_id=t.id AND r.state='pending' AND r.blocking)
                 OR EXISTS(SELECT 1 FROM checklist.relations r
                           LEFT JOIN checklist.tickets p ON p.project_id=r.project_id AND p.id=r.target_task_id AND r.state<>'unresolved'
                           LEFT JOIN checklist.statuses ps ON ps.project_id=p.project_id AND ps.id=p.status_id
                           WHERE r.project_id=t.project_id AND r.source_task_id=t.id
                             AND r.relation='depends_on' AND r.state<>'removed' AND COALESCE(r.required,true)
                             AND (p.id IS NULL OR p.purged OR p.trashed OR COALESCE(ps.category,'')<>'done'))
                ) AS blocked_by_prereq_or_request
         FROM checklist.tickets t
         JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged",
    ).bind(project).bind(task_id).fetch_optional(db).await?)
}

async fn resolve_ticket_destination_live(
    db: &mut PgConnection,
    project: &str,
    sender_session: Option<&str>,
    task_id: &str,
    wait_ids: &[String],
    destination_key: &str,
) -> Result<LiveDestination, Fault> {
    let Some(t) = fetch_ticket_dest(db, project, task_id).await? else {
        return Ok(LiveDestination::Unresolved(json!({
            "kind": "waiting_ticket_missing", "destination_key": destination_key,
            "waiting_task_id": task_id, "wait_ids": wait_ids, "reason": "Waiting ticket no longer exists."
        })));
    };
    if is_closed_ticket(&t) {
        return Ok(LiveDestination::Unresolved(json!({
            "kind": "waiting_ticket_closed", "destination_key": destination_key,
            "waiting_task_id": task_id, "waiting_task_key": t.key, "status_category": t.category,
            "wait_ids": wait_ids, "reason": "Waiting ticket is closed, archived, or trashed."
        })));
    }
    let route = routing::handlers(db, project, Some(task_id), None, Audience::All, sender_session).await?;
    let sids: Vec<String> = route.targets.keys().cloned().collect();
    let caps = routing::session_capabilities(db, &sids).await?;
    let recipients: Vec<Value> = route.targets.values().map(|r| format_recipient_target(r, caps.get(&r.session))).collect();
    let no_handler = t.active_attempt_id.is_none();
    let expected_delivery_status = delivery_status_label(recipients.is_empty(), route.pickup);
    let digest = snapshot_digest(destination_key, &recipients, no_handler)?;
    let next_allowed_step = compute_next_step((project, task_id, &t.key, t.revision), is_pickup_eligible(&t, no_handler));
    Ok(LiveDestination::Ready(ReadyDestination {
        waiting_task_key: Some(t.key), waiting_task_title: Some(t.title), recipients,
        snapshot_digest: digest, no_current_handler: no_handler,
        expected_delivery_status, next_allowed_step,
    }))
}

fn is_closed_ticket(t: &TicketDestRow) -> bool {
    t.trashed || t.archived || matches!(t.category.as_str(), "done" | "canceled")
}

fn is_pickup_eligible(t: &TicketDestRow, no_handler: bool) -> bool {
    t.category == "queued" && t.readiness == "ready"
        && no_handler && !t.assigned_owner && !t.blocked_by_prereq_or_request
}

fn delivery_status_label(no_recipients: bool, pickup: bool) -> &'static str {
    match (no_recipients, pickup) {
        (false, _) => "queued",
        (true, true) => "saved_for_pickup",
        (true, false) => "history_only",
    }
}

async fn resolve_exact_session_live(
    db: &mut PgConnection,
    project: &str,
    target: &DestinationTarget,
) -> Result<LiveDestination, Fault> {
    let Some(sid) = target.exact_session_id.as_deref() else {
        return Ok(LiveDestination::Unresolved(json!({
            "kind": "missing_session", "destination_key": target.destination_key, "wait_ids": target.wait_ids
        })));
    };
    let live = routing::recipient(db, project, sid).await?;
    let Some(sess) = live else {
        return Ok(LiveDestination::Unresolved(json!({
            "kind": "stale_exact_session", "destination_key": target.destination_key,
            "session_id": sid, "recorded_generation": target.exact_session_generation,
            "wait_ids": target.wait_ids,
            "reason": "Exact waiting session is ended, inactive, or no longer authorized in this project."
        })));
    };
    if target.exact_session_generation.is_some_and(|g| g != sess.generation) {
        return Ok(LiveDestination::Unresolved(json!({
            "kind": "stale_exact_session", "destination_key": target.destination_key,
            "session_id": sid, "recorded_generation": target.exact_session_generation,
            "current_generation": sess.generation, "wait_ids": target.wait_ids,
            "reason": "Exact waiting session generation changed since the wait was recorded."
        })));
    }
    if let Some(tid) = target.waiting_task_id.as_deref()
        && !live_ticket_exists(db, project, tid).await?
    {
        return Ok(LiveDestination::Unresolved(json!({
            "kind": "waiting_ticket_missing", "destination_key": target.destination_key,
            "waiting_task_id": tid, "wait_ids": target.wait_ids,
            "reason": "Attached waiting ticket is purged, trashed, or missing."
        })));
    }
    let caps = routing::session_capabilities(db, &[sid.to_owned()]).await?;
    let cap = caps.get(sid);
    let rec = json!({
        "session_id": sess.session_id, "role": "exact_waiter", "actor_display": sess.label,
        "authorization_generation": sess.generation, "attempt_id": Value::Null,
        "delivery_capability": cap.map_or("pickup_only", |c| c.capability.wire()),
        "capability_reason": cap.map_or("Authenticated MCP pickup.", |c| c.reason)
    });
    let recipients = vec![rec];
    let digest = snapshot_digest(&target.destination_key, &recipients, false)?;
    let next_step = json!({
        "tool": "session_inbox", "kind": "read",
        "arguments": {"project_id": project},
        "summary": "Review scoped notice in session_inbox before taking action."
    });
    Ok(LiveDestination::Ready(ReadyDestination {
        waiting_task_key: target.waiting_task_key.clone(),
        waiting_task_title: target.waiting_task_title.clone(),
        recipients, snapshot_digest: digest, no_current_handler: false,
        expected_delivery_status: "queued", next_allowed_step: next_step,
    }))
}

fn format_recipient_target(t: &routing::Target, cap: Option<&RecipientCapability>) -> Value {
    json!({
        "session_id": t.session, "role": t.role, "actor_display": t.display,
        "authorization_generation": t.generation, "attempt_id": t.attempt,
        "delivery_capability": cap.map_or("pickup_only", |c| c.capability.wire()),
        "capability_reason": cap.map_or("Authenticated MCP pickup.", |c| c.reason)
    })
}

async fn live_ticket_exists(db: &mut PgConnection, project: &str, task_id: &str) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.tickets
         WHERE project_id=$1 AND id=$2 AND NOT purged AND NOT trashed)",
    ).bind(project).bind(task_id).fetch_one(db).await?)
}

fn compute_next_step(
    (project, task_id, key, rev): (&str, &str, &str, i64),
    pickup_eligible: bool,
) -> Value {
    if pickup_eligible {
        return json!({
            "tool": "work_claim", "kind": "command",
            "arguments": {"project_id": project, "task_id": task_id, "expected_revision": rev, "phase": "implementation"},
            "summary": format!("Inspect context and claim {key} when ready.")
        });
    }
    json!({
        "tool": "task_context", "kind": "read",
        "arguments": {"project_id": project, "task_id": task_id},
        "summary": format!("Read updated context on {key} and continue authorized work.")
    })
}
