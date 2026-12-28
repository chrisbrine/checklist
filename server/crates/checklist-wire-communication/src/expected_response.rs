//! Pure expected-response validation and JSON state transitions (CL-649).

use crate::message_semantics::ExpectedResponseState;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExpectedReplyFrom {
    Session { session_id: String },
    Role { role: String },
}

pub fn validate_reply_inputs(
    expects_reply: bool,
    from: Option<&ExpectedReplyFrom>,
    action: Option<&str>,
    reply_to: Option<&str>,
) -> Result<(), &'static str> {
    if let Some(action) = action
        && (!matches!(action, "resolve" | "withdraw")
            || reply_to.is_none()
            || expects_reply
            || from.is_some())
    {
        return Err("expected_reply_action");
    }
    let Some(from) = from else {
        return Ok(());
    };
    if !expects_reply {
        return Err("expected_reply_from");
    }
    if let ExpectedReplyFrom::Role { role } = from
        && !matches!(
            role.as_str(),
            "handler" | "triage_orchestrator" | "recipient" | "all_recipients"
        )
    {
        return Err("expected_reply_from");
    }
    Ok(())
}

/// Build the initial `expected_response` JSON object stored in `messages.details`.
pub fn initial_expectation(
    sender: (&str, &str),
    mode: (&str, bool),
    responsible_role: Option<String>,
    recipients: Vec<Value>,
    now: &str,
) -> Value {
    let (sender_session, sender_kind) = sender;
    let (mode_name, explicit_recipient) = mode;
    let required_count = recipients.len().max(1);
    json!({
        "state": ExpectedResponseState::Pending.wire(),
        "mode": mode_name,
        "explicit_recipient": explicit_recipient,
        "sender_session_id": sender_session,
        "sender_kind": sender_kind,
        "responsible_role": responsible_role,
        "recipients": recipients,
        "required_count": required_count,
        "answered_count": 0,
        "answers": [],
        "created_at": now,
        "acknowledgment_satisfies": false,
    })
}

/// Apply a reply, explicit resolve, or sender withdraw transition to `expected_response`.
/// Returns the emitted event kind. Terminal `withdrawn`/`resolved` states record late replies
/// in `answers[]` without reopening `state`.
pub fn apply_response_transition(
    expected: &mut Value,
    is_sender: bool,
    actor_role: Option<&str>,
    ctx: (&str, &str, Option<&str>, &str, &str),
) -> &'static str {
    let (reply_id, actor_session, action, reason, now) = ctx;
    if matches!(expected["state"].as_str(), Some("withdrawn" | "resolved")) {
        let kind = if action == Some("resolve") {
            ExpectedResponseState::Resolved.wire()
        } else {
            ExpectedResponseState::Answered.wire()
        };
        record_answer_entry(expected, (actor_session, reply_id, kind, now));
        return "message_expected_response_answered";
    }
    if expected["answers"]
        .as_array()
        .is_some_and(|entries| entries.iter().any(|a| a["message_id"] == reply_id))
    {
        return "message_expected_response_answered";
    }
    if action == Some("withdraw") {
        expected["state"] = json!(ExpectedResponseState::Withdrawn.wire());
        expected["withdrawn_by_message_id"] = json!(reply_id);
        expected["withdrawn_at"] = json!(now);
        expected["resolution_reason"] = json!(reason);
        return "message_expected_response_withdrawn";
    }
    let target_state = if action == Some("resolve") {
        ExpectedResponseState::Resolved.wire()
    } else {
        ExpectedResponseState::Answered.wire()
    };
    let sender_resolves = action == Some("resolve") && is_sender;
    update_recipient_entries(
        expected,
        actor_role,
        (actor_session, reply_id, target_state, now),
        sender_resolves,
    );
    record_answer_entry(expected, (actor_session, reply_id, target_state, now));
    recompute_aggregate_state(expected, action, reply_id, now);
    if action == Some("resolve") {
        expected["resolution_reason"] = json!(reason);
        "message_expected_response_resolved"
    } else {
        "message_expected_response_answered"
    }
}

fn update_recipient_entries(
    expected: &mut Value,
    actor_role: Option<&str>,
    (actor_session, reply_id, target_state, now): (&str, &str, &str, &str),
    sender_resolves: bool,
) {
    let responsible_role = expected["responsible_role"].as_str().map(str::to_owned);
    let sender = expected["sender_session_id"].as_str().map(str::to_owned);
    let Some(list) = expected["recipients"].as_array_mut() else {
        return;
    };
    let mut matched = false;
    for entry in list.iter_mut() {
        let is_caller = entry["session_id"] == actor_session;
        let still_open = entry["state"] == "pending";
        if !still_open || (!is_caller && !sender_resolves) {
            continue;
        }
        entry["state"] = json!(target_state);
        entry["answered_by_message_id"] = json!(reply_id);
        entry["answered_by_session_id"] = json!(actor_session);
        entry["resolved_at"] = json!(now);
        matched = true;
        if !sender_resolves {
            break;
        }
    }
    if !matched && !sender_resolves && (actor_role.is_some() || list.is_empty()) {
        record_handoff_answer(
            list,
            actor_role,
            (responsible_role.as_deref(), sender.as_deref()),
            (actor_session, reply_id, target_state, now),
        );
    }
}

fn record_handoff_answer(
    list: &mut Vec<Value>,
    actor_role: Option<&str>,
    (responsible_role, sender): (Option<&str>, Option<&str>),
    (actor_session, reply_id, target_state, now): (&str, &str, &str, &str),
) {
    let role = actor_role
        .or_else(|| responsible_role.filter(|r| *r != "all_recipients"))
        .unwrap_or("handler");
    if !role_matches(responsible_role, &[role]) {
        return;
    }
    if let Some(slot) = list
        .iter_mut()
        .find(|e| role_slot_pending(e, role, &[role], sender))
    {
        slot["state"] = json!(target_state);
        slot["answered_by_message_id"] = json!(reply_id);
        slot["answered_by_session_id"] = json!(actor_session);
        slot["resolved_at"] = json!(now);
        return;
    }
    // Another open role is not a substitute for the one this responder holds.
    if !list.is_empty() {
        return;
    }
    list.push(json!({
        "session_id": actor_session,
        "role": role,
        "state": target_state,
        "answered_by_message_id": reply_id,
        "answered_by_session_id": actor_session,
        "resolved_at": now,
    }));
}

fn record_answer_entry(
    expected: &mut Value,
    (actor_session, reply_id, target_state, now): (&str, &str, &str, &str),
) {
    let Some(answers) = expected["answers"].as_array_mut() else {
        return;
    };
    if !answers.iter().any(|a| a["message_id"] == reply_id) {
        answers.push(json!({
            "message_id": reply_id,
            "session_id": actor_session,
            "kind": target_state,
            "recorded_at": now,
        }));
    }
}

fn recompute_aggregate_state(
    expected: &mut Value,
    action: Option<&str>,
    reply_id: &str,
    now: &str,
) {
    let list = expected["recipients"].as_array();
    let total = list.map_or(0, Vec::len);
    let done = list.map_or(0, |items| {
        items
            .iter()
            .filter(|e| matches!(e["state"].as_str(), Some("answered" | "resolved")))
            .count()
    });
    let required = expected["required_count"]
        .as_u64()
        .map_or(total.max(1), |n| (n as usize).max(1));
    expected["answered_count"] = json!(done);
    let next_state = if done >= required {
        if action == Some("resolve") {
            ExpectedResponseState::Resolved
        } else {
            ExpectedResponseState::Answered
        }
    } else if done > 0 {
        ExpectedResponseState::PartiallyAnswered
    } else {
        ExpectedResponseState::Pending
    };
    expected["state"] = json!(next_state.wire());
    if !next_state.is_open() {
        expected["resolved_by_message_id"] = json!(reply_id);
        expected["resolved_at"] = json!(now);
    }
}

/// True when `expected` is open and still requires a response from `caller_session`
/// given the caller's delivery role(s) (`caller_roles`).
pub fn session_owes_reply(expected: &Value, caller_session: &str, caller_roles: &[&str]) -> bool {
    let open = expected["state"]
        .as_str()
        .and_then(ExpectedResponseState::from_wire)
        .is_some_and(ExpectedResponseState::is_open);
    if !open || expected["sender_session_id"] == caller_session {
        return false;
    }
    let Some(list) = expected["recipients"].as_array() else {
        return role_matches(expected["responsible_role"].as_str(), caller_roles);
    };
    if list
        .iter()
        .any(|r| r["session_id"] == caller_session && r["state"] == "pending")
    {
        return true;
    }
    let Some(role) = expected["responsible_role"].as_str() else {
        return false;
    };
    if !role_matches(Some(role), caller_roles) {
        return false;
    }
    if list.is_empty() {
        return true;
    }
    list.iter().any(|entry| {
        role_slot_pending(
            entry,
            role,
            caller_roles,
            expected["sender_session_id"].as_str(),
        )
    })
}

fn role_slot_pending(
    entry: &Value,
    role: &str,
    caller_roles: &[&str],
    sender: Option<&str>,
) -> bool {
    // A sender cannot owe itself an answer, including in historical records.
    if entry["state"] != "pending" || sender.is_some_and(|id| entry["session_id"] == id) {
        return false;
    }
    if role == "recipient" && entry["role"].is_null() {
        return true;
    }
    // Children have independent slots. Only a verified holder or orchestrator
    // can inherit another session's role, never another child's obligation.
    caller_roles
        .iter()
        .any(|r| matches!(*r, "handler" | "triage_orchestrator") && entry["role"] == *r)
}

fn role_matches(responsible_role: Option<&str>, caller_roles: &[&str]) -> bool {
    let Some(role) = responsible_role else {
        return false;
    };
    if matches!(role, "all_recipients" | "recipient") {
        return !caller_roles.is_empty();
    }
    caller_roles.contains(&role)
}

#[cfg(test)]
mod child_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn question() -> Value {
        initial_expectation(
            ("sender", "agent"),
            ("tracked", false),
            Some("all_recipients".into()),
            vec![
                json!({"session_id":"old","role":"handler","state":"pending"}),
                json!({"session_id":"coord","role":"triage_orchestrator","state":"pending"}),
            ],
            "then",
        )
    }

    #[test]
    fn handoff_answer_is_not_a_request_to_answer_for_the_coordinator() {
        let mut exp = question();
        apply_response_transition(
            &mut exp,
            false,
            Some("handler"),
            ("reply", "new", None, "", "now"),
        );
        assert_eq!(exp["state"], "partially_answered");
        assert!(!session_owes_reply(&exp, "new", &["handler"]));
        assert!(session_owes_reply(&exp, "coord", &["triage_orchestrator"]));
        apply_response_transition(
            &mut exp,
            false,
            Some("handler"),
            ("again", "new", None, "", "now"),
        );
        assert_eq!(exp["answered_count"], 1);
    }

    #[test]
    fn two_distinct_duties_after_takeover_require_deliberate_answers() {
        let mut exp = question();
        apply_response_transition(
            &mut exp,
            false,
            Some("handler"),
            ("one", "coord", None, "", "now"),
        );
        assert!(session_owes_reply(
            &exp,
            "coord",
            &["handler", "triage_orchestrator"]
        ));
        apply_response_transition(
            &mut exp,
            false,
            Some("handler"),
            ("two", "coord", None, "", "now"),
        );
        assert_eq!(exp["state"], "answered");
        assert_eq!(exp["recipients"][1]["answered_by_message_id"], "one");
        assert!(!session_owes_reply(&exp, "coord", &["handler"]));
    }
}
