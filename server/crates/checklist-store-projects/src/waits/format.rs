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

fn lookup<'a, V>(map: &'a BTreeMap<(String, String), V>, p: &str, id: &str) -> Option<&'a V> {
    map.get(&(p.to_owned(), id.to_owned()))
}

pub(super) fn project_wait(row: &RawWaitRow, maps: &LookupMaps, direction: Option<&str>) -> Value {
    let (waiter, target) = (build_waiter(row, maps), build_target(row, maps));
    let release_event = row.details["release_event"]
        .as_str()
        .unwrap_or("completion");
    let release_met = target_release_met(&target, release_event, &row.state);
    let mut out = json!({
        "id": row.id, "wait_id": row.id, "project_id": row.project_id, "revision": row.revision,
        "wait_kind": "coordination_wait", "state": row.state, "reason": row.details["reason"],
        "responsible_party": row.details["responsible_party"], "release_event": release_event,
        "release_condition_met": release_met, "waiter": waiter, "target": target,
        "waiting_task_id": row.task_id, "target_id": row.parent_id, "created_at": row.created_at,
        "created_by_session_id": row.details["created_by_session_id"],
        "withdrawn_reason": row.details["withdrawn_reason"],
        "release_reason": row.details["release_reason"],
        "released_by_event": row.details["released_by_event"],
        "grants_authority": false, "changes_readiness": false, "subscribes_session": false
    });
    if let Some(dir) = direction {
        out["direction"] = json!(dir);
    }
    out
}

fn build_waiter(row: &RawWaitRow, maps: &LookupMaps) -> Value {
    let raw = &row.details["waiter"];
    let ticket = row
        .task_id
        .as_deref()
        .and_then(|id| lookup(&maps.tickets, &row.project_id, id));
    if raw["kind"].as_str().unwrap_or("ticket_handler") == "session" {
        return build_session_waiter(row, raw, ticket, maps);
    }
    json!({
        "kind": "ticket_handler", "follows_current_handler": true, "task_id": row.task_id,
        "key": ticket.map(|t| t.key.as_str()), "title": ticket.map(|t| t.title.as_str()),
        "status_name": ticket.map(|t| t.status_name.as_str()),
        "status_category": ticket.map(|t| t.status_category.as_str()),
        "readiness": ticket.map(|t| t.readiness.as_str()),
        "current_recipient": ticket.and_then(ticket_handler_json)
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
    let sess = lookup(&maps.sessions, &row.project_id, session_id);
    let state = session_binding_state(sess, expected_gen);
    let recipient = (state == "active").then(|| {
        json!({
            "kind": "session", "session_id": session_id,
            "authorization_generation": sess.map(|s| s.authorization_generation),
            "provider": sess.map(|s| s.provider.as_str()),
            "actor_display": sess.and_then(|s| s.display.as_deref())
        })
    });
    json!({
        "kind": "session", "follows_current_handler": false, "bound_recipient_only": true,
        "session_id": session_id, "bound_generation": expected_gen,
        "current_generation": sess.map(|s| s.authorization_generation),
        "provider": sess.map(|s| s.provider.as_str()),
        "actor_display": sess.and_then(|s| s.display.as_deref()),
        "binding_state": state, "task_id": row.task_id,
        "key": ticket.map(|t| t.key.as_str()), "title": ticket.map(|t| t.title.as_str()),
        "current_recipient": recipient
    })
}

fn build_target(row: &RawWaitRow, maps: &LookupMaps) -> Value {
    let raw = &row.details["target"];
    let target_id = row.parent_id.as_deref().unwrap_or_default();
    match raw["kind"].as_str().unwrap_or("ticket") {
        "triage" => {
            let tr = lookup(&maps.triages, &row.project_id, target_id);
            json!({
                "kind": "triage", "triage_id": target_id,
                "key": tr.map(|t| t.key.as_str()), "name": tr.map(|t| t.name.as_str()),
                "archived": tr.map(|t| t.archived),
                "orchestrator_session_id": tr.and_then(|t| t.orchestrator_session_id.as_deref())
            })
        }
        "session" => {
            let s = lookup(&maps.sessions, &row.project_id, target_id);
            json!({
                "kind": "session", "session_id": target_id,
                "provider": s.map(|x| x.provider.as_str()),
                "actor_display": s.and_then(|x| x.display.as_deref()),
                "binding_state": session_binding_state(s, raw["authorization_generation"].as_i64())
            })
        }
        _ => {
            let t = lookup(&maps.tickets, &row.project_id, target_id);
            json!({
                "kind": "ticket", "task_id": target_id,
                "key": t.map(|x| x.key.as_str()), "title": t.map(|x| x.title.as_str()),
                "status_name": t.map(|x| x.status_name.as_str()),
                "status_category": t.map(|x| x.status_category.as_str()),
                "archived": t.map(|x| x.archived), "trashed": t.map(|x| x.trashed),
                "current_handler": t.and_then(ticket_handler_json)
            })
        }
    }
}

fn ticket_handler_json(t: &TicketMeta) -> Option<Value> {
    let session_id = t.handler_session_id.as_deref()?;
    Some(json!({
        "kind": "ticket_handler", "attempt_id": t.handler_attempt_id, "session_id": session_id,
        "actor_display": t.handler_display, "provider": t.handler_provider,
        "authorization_generation": t.handler_generation
    }))
}

fn session_binding_state(sess: Option<&SessionMeta>, expected_gen: Option<i64>) -> &'static str {
    let Some(s) = sess else { return "missing" };
    if s.ended || !matches!(s.state.as_str(), "active" | "connected") {
        "ended"
    } else if !s.grant_active {
        "revoked"
    } else if expected_gen.is_some_and(|g| g != s.authorization_generation) {
        "stale_generation"
    } else {
        "active"
    }
}

fn target_release_met(target: &Value, release_event: &str, state: &str) -> bool {
    if state != "active" || release_event != "completion" {
        return false;
    }
    match target["kind"].as_str() {
        Some("ticket") => matches!(
            target["status_category"].as_str(),
            Some("done" | "canceled")
        ),
        Some("triage") => target["archived"] == true,
        _ => false,
    }
}
