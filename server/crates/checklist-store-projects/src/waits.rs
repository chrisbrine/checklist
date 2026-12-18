//! Shared coordination wait validation and indexed projection queries (CL-651).
//!
//! Coordination waits live in `checklist.workflow_records` under `family = 'coordination_wait'`
//! with a companion session-index row (`family = 'coordination_wait_session'`) for exact-session
//! waits. They are strictly distinct from mandatory prerequisites (`relations.required = true`),
//! ordering preferences (`relations.required = false`), and resource waits (`attempts.details`).

mod format;
mod hydrate;
mod queries;

pub use queries::{
    WaitFilter, load_session_waits, load_task_waits, load_tasks_waits_map, load_wait_by_id,
    load_waits_filtered, load_waits_for_target,
};

use crate::Fault;
use crate::checkpoint::invalid;
use checklist_domain::identity::{Digest, identifier_valid};
use serde_json::{Value, json};

pub const COORDINATION_WAIT_FAMILY: &str = "coordination_wait";
pub const COORDINATION_WAIT_SESSION_FAMILY: &str = "coordination_wait_session";
const MAX_WAIT_REASON_BYTES: usize = 2_000;
const RELEASE_EVENTS: [&str; 6] = [
    "completion",
    "blocker_change",
    "handoff",
    "decision",
    "review_verdict",
    "manual",
];
const RESPONSIBLE_ROLES: [&str; 4] = ["implementer", "reviewer", "coordinator", "owner"];

/// Deterministic index-row ID for exact-session waits in `workflow_records`.
pub fn session_index_id(wait_id: &str) -> String {
    format!("ws:{wait_id}")
}

/// Validate and trim a coordination wait reason string.
pub fn validate_reason(value: Option<&Value>, field: &str) -> Result<String, Fault> {
    let raw = value
        .and_then(Value::as_str)
        .ok_or_else(|| invalid(field, "non-empty string"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_WAIT_REASON_BYTES || trimmed.contains('\0') {
        return Err(invalid(
            field,
            &format!("non-empty string up to {MAX_WAIT_REASON_BYTES} bytes"),
        ));
    }
    crate::checkpoint::reject_credentials_in_text(trimmed, field)?;
    Ok(trimmed.to_owned())
}

/// Parse and validate `release_event`.
pub fn parse_release_event(value: Option<&Value>) -> Result<&'static str, Fault> {
    let raw = value
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("release_event", "one of completion, blocker_change, handoff, decision, review_verdict, manual"))?;
    RELEASE_EVENTS
        .iter()
        .copied()
        .find(|&allowed| allowed == raw)
        .ok_or_else(|| invalid("release_event", "one of completion, blocker_change, handoff, decision, review_verdict, manual"))
}

/// Parse and validate `responsible_party` (`{"kind":"role","role":...}` or `{"kind":"session","session_id":...}`).
pub fn parse_responsible_party(value: Option<&Value>) -> Result<Value, Fault> {
    let obj = value
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("responsible_party", "object with kind role or session"))?;
    match obj.get("kind").and_then(Value::as_str) {
        Some("role") => {
            if obj.len() != 2 {
                return Err(invalid("responsible_party", "{kind: 'role', role}"));
            }
            let role = obj
                .get("role")
                .and_then(Value::as_str)
                .filter(|r| RESPONSIBLE_ROLES.contains(r))
                .ok_or_else(|| invalid("responsible_party", "role in implementer|reviewer|coordinator|owner"))?;
            Ok(json!({"kind": "role", "role": role}))
        }
        Some("session") => {
            if obj.len() != 2 {
                return Err(invalid("responsible_party", "{kind: 'session', session_id}"));
            }
            let session_id = obj
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|s| identifier_valid(s))
                .ok_or_else(|| invalid("responsible_party", "valid session_id"))?;
            Ok(json!({"kind": "session", "session_id": session_id}))
        }
        _ => Err(invalid("responsible_party", "kind must be 'role' or 'session'")),
    }
}

/// Compute canonical deduplication key for an active wait relationship.
pub fn dedup_key(
    waiter_kind: &str,
    waiter_task_id: Option<&str>,
    waiter_session_id: Option<&str>,
    target_kind: &str,
    target_id: &str,
    release_event: &str,
) -> Result<String, Fault> {
    let payload = json!([
        "coordination_wait:v1",
        waiter_kind,
        waiter_task_id,
        waiter_session_id,
        target_kind,
        target_id,
        release_event
    ]);
    Ok(Digest::canonical(&payload)?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_responsible_party_and_release_events() {
        assert_eq!(parse_release_event(Some(&json!("completion"))).unwrap(), "completion");
        assert!(parse_release_event(Some(&json!("unknown"))).is_err());
        let role = parse_responsible_party(Some(&json!({"kind":"role","role":"coordinator"}))).unwrap();
        assert_eq!(role["role"], "coordinator");
        assert!(parse_responsible_party(Some(&json!({"kind":"role","role":"admin"}))).is_err());
        let sess = parse_responsible_party(Some(&json!({"kind":"session","session_id":"sess-1"}))).unwrap();
        assert_eq!(sess["session_id"], "sess-1");
        assert!(parse_responsible_party(Some(&json!({"kind":"session","session_id":"s","extra":1}))).is_err());
    }

    #[test]
    fn dedup_key_is_deterministic_and_sensitive_to_fields() {
        let a = dedup_key("ticket_handler", Some("t1"), None, "ticket", "t2", "completion").unwrap();
        let b = dedup_key("ticket_handler", Some("t1"), None, "ticket", "t2", "completion").unwrap();
        let c = dedup_key("ticket_handler", Some("t1"), None, "ticket", "t2", "handoff").unwrap();
        assert_eq!(a, b);
        assert_ne!(a, c);
    }
}
