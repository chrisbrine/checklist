//! Formatting and live-recipient enrichment for projected coordination waits (CL-651).

use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(super) struct TicketMeta {
    pub key: String,
    pub title: String,
    pub status_name: String,
    pub status_category: String,
    pub readiness: String,
    pub archived: bool,
    pub trashed: bool,
    pub handler_attempt_id: Option<String>,
    pub handler_session_id: Option<String>,
    pub handler_display: Option<String>,
    pub handler_provider: Option<String>,
    pub handler_generation: Option<i64>,
}

#[derive(Clone)]
pub(super) struct TriageMeta {
    pub key: String,
    pub name: String,
    pub archived: bool,
    pub orchestrator_session_id: Option<String>,
}

#[derive(Clone)]
pub(super) struct SessionMeta {
    pub provider: String,
    pub state: String,
    pub authorization_generation: i64,
    pub ended: bool,
    pub display: Option<String>,
    pub grant_active: bool,
}

#[derive(sqlx::FromRow)]
pub(super) struct RawWaitRow {
    pub project_id: String,
    pub id: String,
    pub revision: i64,
    pub task_id: Option<String>,
    pub parent_id: Option<String>,
    pub state: String,
    pub created_at: Option<String>,
    pub details: Value,
}

pub(super) struct LookupMaps {
    pub tickets: BTreeMap<(String, String), TicketMeta>,
    pub triages: BTreeMap<(String, String), TriageMeta>,
    pub sessions: BTreeMap<(String, String), SessionMeta>,
}

pub(super) fn project_wait(row: &RawWaitRow, maps: &LookupMaps, direction: Option<&str>) -> Value {
    let waiter = build_waiter(row, maps);
    let target = build_target(row, maps);
    let release_event = row.details["release_event"].as_str().unwrap_or("completion");
    let release_met = target_release_met(&target, release_event, &row.state);
    let mut out = json!({
        "id": row.id,
        "wait_id": row.id,
        "project_id": row.project_id,
        "revision": row.revision,
        "wait_kind": "coordination_wait",
        "state": row.state,
        "reason": row.details["reason"],
        "responsible_party": row.details["responsible_party"],
        "release_event": release_event,
        "release_condition_met": release_met,
        "waiter": waiter,
        "target": target,
        "waiting_task_id": row.task_id,
        "target_id": row.parent_id,
        "created_at": row.created_at,
        "created_by_session_id": row.details["created_by_session_id"],
        "withdrawn_reason": row.details["withdrawn_reason"],
        "release_reason": row.details["release_reason"],
        "released_by_event": row.details["released_by_event"],
        "grants_authority": false,
        "changes_readiness": false,
        "subscribes_session": false
    });
    if let Some(dir) = direction {
        out["direction"] = json!(dir);
    }
    out
}

fn build_waiter(row: &RawWaitRow, maps: &LookupMaps) -> Value {
    let raw = &row.details["waiter"];
    let kind = raw["kind"].as_str().unwrap_or("ticket_handler");
    let ticket = row
        .task_id
        .as_deref()
        .and_then(|tid| maps.tickets.get(&(row.project_id.clone(), tid.to_owned())));
    if kind == "session" {
        return build_session_waiter(row, raw, ticket, maps);
    }
    let current_recipient = ticket.and_then(ticket_handler_json);
    json!({
        "kind": "ticket_handler",
        "follows_current_handler": true,
        "task_id": row.task_id,
        "key": ticket.map(|t| t.key.as_str()),
        "title": ticket.map(|t| t.title.as_str()),
        "status_name": ticket.map(|t| t.status_name.as_str()),
        "status_category": ticket.map(|t| t.status_category.as_str()),
        "readiness": ticket.map(|t| t.readiness.as_str()),
        "current_recipient": current_recipient
    })
}

fn build_session_waiter(
    row: &RawWaitRow,
    raw: &Value,
    ticket: Option<&TicketMeta>,
    maps: &LookupMaps,
) -> Value {
    let session_id = raw["session_id"].as_str().unwrap_or_default();
    let expected_gen = raw["authorization_generation"].as_i64();
    let sess = maps
        .sessions
        .get(&(row.project_id.clone(), session_id.to_owned()));
    let binding_state = session_binding_state(sess, expected_gen);
    json!({
        "kind": "session",
        "follows_current_handler": false,
        "bound_recipient_only": true,
        "session_id": session_id,
        "bound_generation": expected_gen,
        "current_generation": sess.map(|s| s.authorization_generation),
        "provider": sess.map(|s| s.provider.as_str()),
        "actor_display": sess.and_then(|s| s.display.as_deref()),
        "binding_state": binding_state,
        "task_id": row.task_id,
        "key": ticket.map(|t| t.key.as_str()),
        "title": ticket.map(|t| t.title.as_str()),
        "current_recipient": (binding_state == "active").then(|| json!({
            "kind": "session",
            "session_id": session_id,
            "authorization_generation": sess.map(|s| s.authorization_generation),
            "provider": sess.map(|s| s.provider.as_str()),
            "actor_display": sess.and_then(|s| s.display.as_deref())
        }))
    })
}

fn build_target(row: &RawWaitRow, maps: &LookupMaps) -> Value {
    let raw = &row.details["target"];
    let kind = raw["kind"].as_str().unwrap_or("ticket");
    let target_id = row.parent_id.as_deref().unwrap_or_default();
    match kind {
        "triage" => {
            let tr = maps
                .triages
                .get(&(row.project_id.clone(), target_id.to_owned()));
            json!({
                "kind": "triage",
                "triage_id": target_id,
                "key": tr.map(|t| t.key.as_str()),
                "name": tr.map(|t| t.name.as_str()),
                "archived": tr.map(|t| t.archived),
                "orchestrator_session_id": tr.and_then(|t| t.orchestrator_session_id.as_deref())
            })
        }
        "session" => {
            let sess = maps
                .sessions
                .get(&(row.project_id.clone(), target_id.to_owned()));
            json!({
                "kind": "session",
                "session_id": target_id,
                "provider": sess.map(|s| s.provider.as_str()),
                "actor_display": sess.and_then(|s| s.display.as_deref()),
                "binding_state": session_binding_state(sess, raw["authorization_generation"].as_i64())
            })
        }
        _ => {
            let t = maps
                .tickets
                .get(&(row.project_id.clone(), target_id.to_owned()));
            json!({
                "kind": "ticket",
                "task_id": target_id,
                "key": t.map(|t| t.key.as_str()),
                "title": t.map(|t| t.title.as_str()),
                "status_name": t.map(|t| t.status_name.as_str()),
                "status_category": t.map(|t| t.status_category.as_str()),
                "archived": t.map(|t| t.archived),
                "trashed": t.map(|t| t.trashed),
                "current_handler": t.and_then(ticket_handler_json)
            })
        }
    }
}

fn ticket_handler_json(t: &TicketMeta) -> Option<Value> {
    let session_id = t.handler_session_id.as_deref()?;
    Some(json!({
        "kind": "ticket_handler",
        "attempt_id": t.handler_attempt_id,
        "session_id": session_id,
        "actor_display": t.handler_display,
        "provider": t.handler_provider,
        "authorization_generation": t.handler_generation
    }))
}

fn session_binding_state(sess: Option<&SessionMeta>, expected_gen: Option<i64>) -> &'static str {
    let Some(s) = sess else {
        return "missing";
    };
    if s.ended || !matches!(s.state.as_str(), "active" | "connected") {
        return "ended";
    }
    if !s.grant_active {
        return "revoked";
    }
    if expected_gen.is_some_and(|g| g != s.authorization_generation) {
        return "stale_generation";
    }
    "active"
}

fn target_release_met(target: &Value, release_event: &str, state: &str) -> bool {
    if state != "active" {
        return false;
    }
    if release_event == "completion" && target["kind"] == "ticket" {
        return matches!(target["status_category"].as_str(), Some("done" | "canceled"));
    }
    if release_event == "completion" && target["kind"] == "triage" {
        return target["archived"] == true;
    }
    false
}
