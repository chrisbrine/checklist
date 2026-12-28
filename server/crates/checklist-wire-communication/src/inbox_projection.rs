//! Pure actionable inbox classification, counts, next-action, and read-route projection (CL-646, CL-650).

use crate::{expected_response::session_owes_reply, message_semantics::MessagePurpose};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct NotificationRefPayload {
    pub p: String,
    pub d: String,
    pub m: String,
    pub g: i64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InboxView {
    Actionable,
    History,
    All,
}

impl InboxView {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Actionable => "actionable",
            Self::History => "history",
            Self::All => "all",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, (&'static str, &'static str)> {
        match raw {
            "actionable" => Ok(Self::Actionable),
            "history" => Ok(Self::History),
            "all" => Ok(Self::All),
            _ => Err(("view", "actionable, history, or all")),
        }
    }
}

pub fn parse_action_types(
    value: &Value,
) -> Result<Option<Vec<String>>, (&'static str, &'static str)> {
    if value.is_null() {
        return Ok(None);
    }
    let Some(items) = value.as_array() else {
        return Err(("action_types", "array of action type strings"));
    };
    if items.len() > 20 {
        return Err(("action_types", "at most 20 action types"));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let Some(raw) = item.as_str() else {
            return Err(("action_types", "array of action type strings"));
        };
        let valid = matches!(
            raw,
            "unread" | "expects_reply" | "owner_direction" | "human_answer" | "changes"
        ) || MessagePurpose::from_wire(raw).is_some();
        if !valid {
            return Err(("action_types", "known action type"));
        }
        if !out.iter().any(|existing: &String| existing == raw) {
            out.push(raw.to_owned());
        }
    }
    Ok(Some(out))
}

pub fn parse_opt_str<'a>(
    args: &'a Value,
    field: &'static str,
) -> Result<Option<&'a str>, &'static str> {
    let Some(value) = args.get(field) else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    value
        .as_str()
        .filter(|s| !s.trim().is_empty() && s.len() <= 4000 && !s.contains('\0'))
        .map(Some)
        .ok_or(field)
}

pub fn build_inbox_item(
    project_id: &str,
    message_id: &str,
    message: Value,
    deliveries: Vec<Value>,
    caller_session: &str,
    current_role: Option<&str>,
) -> (Value, Vec<String>) {
    let reasons = classify_action_reasons(&message, &deliveries, caller_session, current_role);
    let next_actions = build_next_actions(&message, &deliveries, &reasons, current_role);
    let item = json!({
        "project_id": project_id,
        "message_id": message_id,
        "message": message,
        "deliveries": deliveries,
        "delivery_count": deliveries.len(),
        "action_reasons": reasons,
        "next_actions": next_actions,
    });
    (item, reasons)
}

pub fn exact_envelope(item: Value, native_recovery: Vec<Value>, carry_deferred: bool) -> Value {
    let mut out = json!({
        "view": "exact",
        "item": item,
        "skipped_malformed": 0,
        "native_recovery": native_recovery,
        "has_more": false,
        "next_cursor": Value::Null,
    });
    if carry_deferred {
        out["carry_pending"] = json!(true);
    }
    out
}

pub fn actionable_envelope(
    items: Vec<Value>,
    view: InboxView,
    counts: Value,
    paging: (i64, bool, Option<String>, String),
    recovery: (Vec<Value>, bool),
) -> Value {
    let (skipped_malformed, has_more, next_cursor, since_cursor) = paging;
    let (native_recovery, carry_deferred) = recovery;
    let mut out = json!({
        "view": view.wire(),
        "items": items,
        "pending_counts": counts,
        "skipped_malformed": skipped_malformed,
        "native_recovery": native_recovery,
        "has_more": has_more,
        "next_cursor": next_cursor,
        "since_cursor": since_cursor,
    });
    if carry_deferred {
        out["carry_pending"] = json!(true);
    }
    out
}

/// Build a compact `read_route` pointing back to `session_inbox` for one exact delivery.
pub fn read_route(project_id: &str, delivery_id: &str, notification_ref: Option<&str>) -> Value {
    let mut args = json!({"project_id": project_id, "delivery_id": delivery_id});
    if let Some(token) = notification_ref {
        args["notification_ref"] = json!(token);
    }
    json!({
        "tool": "session_inbox",
        "kind": "read",
        "arguments": args,
    })
}

/// Classify all actionable reasons on a deduplicated message + its deliveries for `caller_session`.
fn classify_action_reasons(
    message: &Value,
    deliveries: &[Value],
    caller_session: &str,
    current_role: Option<&str>,
) -> Vec<String> {
    let mut reasons = BTreeSet::new();
    let has_unread = deliveries
        .iter()
        .any(|d| d["state"] == "queued" && d["acknowledged_at"].is_null());
    if has_unread {
        reasons.insert("unread".to_owned());
    }
    if message["origin"] == "human_ui"
        && message["requires_action"] == true
        && message["addressed"] != true
    {
        reasons.insert("owner_direction".to_owned());
    }
    if message["protected_notice"] == "human_request_answer" && has_unread {
        reasons.insert("human_answer".to_owned());
    }
    if message
        .get("expected_response")
        .is_some_and(|exp| session_owes_reply(exp, caller_session, current_role.as_slice()))
    {
        reasons.insert("expects_reply".to_owned());
    }
    if let Some(purpose) = message["purpose"].as_str()
        && MessagePurpose::from_wire(purpose).is_some()
    {
        reasons.insert(purpose.to_owned());
    }
    if matches!(message["kind"].as_str(), Some("correction" | "retraction")) {
        reasons.insert("changes".to_owned());
    }
    reasons.into_iter().collect()
}

/// Suggest next actions (`message_ack`, linked `message_send`) for a deduplicated inbox item.
fn build_next_actions(
    message: &Value, deliveries: &[Value], reasons: &[String], current_role: Option<&str>,
) -> Vec<Value> {
    let mut actions = Vec::new();
    let project_id = message["project_id"].as_str().unwrap_or_default();
    if let Some(unread) = deliveries
        .iter()
        .find(|d| d["state"] == "queued" && d["acknowledged_at"].is_null())
        && let Some(del_id) = unread["id"].as_str()
    {
        actions.push(json!({
            "tool": "message_ack",
            "kind": "command",
            "arguments": {"project_id": project_id, "delivery_id": del_id},
            "reason": "Acknowledge receipt of this delivery after reading.",
        }));
    }
    if reasons.iter().any(|r| r == "expects_reply")
        && let Some(msg_id) = message["id"].as_str()
    {
        let mut args = json!({"project_id": project_id, "reply_to": msg_id});
        if let Some(task) = message["task_id"].as_str() {
            args["task_id"] = json!(task);
        } else if let Some(triage) = message["triage_id"].as_str() {
            args["triage_id"] = json!(triage);
        }
        let reason = match current_role {
            Some("handler") => "Reply as the current ticket holder. Acknowledgment alone does not answer the question.",
            Some("triage_orchestrator") => "Reply as the current Triage orchestrator. Acknowledgment alone does not answer the question.",
            _ => "Send a linked reply (acknowledgment alone does not satisfy expects_reply).",
        };
        actions.push(json!({
            "tool": "message_send",
            "kind": "command",
            "arguments": args,
            "reason": reason,
        }));
    }
    actions
}

fn is_actionable_reason(r: &str) -> bool {
    matches!(
        r,
        "unread" | "expects_reply" | "owner_direction" | "human_answer"
    )
}

pub fn matches_filters(
    reasons: &[String],
    action_types: Option<&[String]>,
    actionable_only: bool,
) -> bool {
    let view_ok = !actionable_only || reasons.iter().any(|r| is_actionable_reason(r));
    let types_ok = match action_types {
        Some(wanted) if !wanted.is_empty() => wanted.iter().any(|w| reasons.iter().any(|r| r == w)),
        _ => true,
    };
    view_ok && types_ok
}

pub fn pending_counts(items: &[(&[Value], &[String])], hit_bound: bool, bound_limit: i64) -> Value {
    let mut unread_deliveries = 0usize;
    let mut unread_messages = 0usize;
    let mut expects_reply = 0usize;
    let mut owner_directions = 0usize;
    let mut human_answers = 0usize;
    let mut actionable_messages = 0usize;
    for &(deliveries, reasons) in items {
        let unread_here = deliveries
            .iter()
            .filter(|d| d["state"] == "queued" && d["acknowledged_at"].is_null())
            .count();
        unread_deliveries += unread_here;
        if unread_here > 0 {
            unread_messages += 1;
        }
        if reasons.iter().any(|r| r == "expects_reply") {
            expects_reply += 1;
        }
        if reasons.iter().any(|r| r == "owner_direction") {
            owner_directions += 1;
        }
        if reasons.iter().any(|r| r == "human_answer") {
            human_answers += 1;
        }
        if reasons.iter().any(|r| is_actionable_reason(r)) {
            actionable_messages += 1;
        }
    }
    json!({
        "unread_deliveries": unread_deliveries,
        "unread_messages": unread_messages,
        "expects_reply": expects_reply,
        "owner_directions": owner_directions,
        "human_answers": human_answers,
        "actionable_messages": actionable_messages,
        "bounded": hit_bound,
        "bound_limit": bound_limit,
    })
}

mod pickup;
pub use pickup::{attach_pending_notes, pending_notes_unavailable, pickup_line};
