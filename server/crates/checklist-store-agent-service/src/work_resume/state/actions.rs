//! Action builders and holder formatting for `work_resume` state classification (CL-645).

use super::{AttemptSnapshot, TicketStateInput, TriageStateInput};
use serde_json::{Value, json};

pub(super) fn recover_action(i: &TicketStateInput<'_>, active: &AttemptSnapshot) -> Value {
    json!({
        "tool": "work_recover",
        "kind": "command",
        "requires_stop_evidence": true,
        "reason": "Active attempt is from an expired store generation or revoked policy authority.",
        "arguments": {
            "project_id": i.project_id,
            "task_id": i.task_id,
            "expected_revision": i.task_revision,
            "attempt_id": active.id,
            "action": "confirm_stopped_revoke",
            "reason": "Recover expired or revoked active attempt before continuing"
        }
    })
}

pub(super) fn returned_claim_action(i: &TicketStateInput<'_>, phase: &str) -> Value {
    json!({
        "tool": "work_claim",
        "kind": "command",
        "reason": "Re-claim returned implementation attempt without scope changes to rotate claim_token and continue.",
        "arguments": {
            "project_id": i.project_id,
            "task_id": i.task_id,
            "expected_revision": i.task_revision,
            "phase": phase,
            "policy_revision": i.policy_revision
        }
    })
}

pub(super) fn unclaimed_ticket_action(i: &TicketStateInput<'_>, state: &str) -> Value {
    let claimable = !i.trashed
        && !i.superseded
        && !i.assigned_owner
        && i.readiness == "ready"
        && i.prereqs_satisfied
        && matches!(i.status_category, "queued" | "blocked");
    if claimable {
        json!({
            "tool": "work_claim",
            "kind": "command",
            "reason": if state == "returned_claim" { "Re-claim returned ticket to continue." } else { "Claim ready ticket to start work." },
            "arguments": {"project_id": i.project_id, "task_id": i.task_id, "expected_revision": i.task_revision, "phase": "implementation", "policy_revision": i.policy_revision}
        })
    } else {
        json!({
            "tool": "task_context",
            "kind": "read",
            "reason": "Ticket is draft, blocked on prerequisites, human-assigned, trashed, superseded, or not in a claimable status.",
            "arguments": {"project_id": i.project_id, "task_id": i.task_id}
        })
    }
}

pub(super) fn takeover_action(i: &TicketStateInput<'_>, reason: &str) -> Value {
    json!({
        "tool": "work_takeover",
        "kind": "command",
        "reason": reason,
        "arguments": {"project_id": i.project_id, "task_id": i.task_id, "expected_revision": i.task_revision, "policy_revision": i.policy_revision, "reason": reason}
    })
}

pub(super) fn continuation_action(i: &TicketStateInput<'_>, active: &AttemptSnapshot) -> Value {
    let reason = match active.details["pending_policy_revision"].as_i64() {
        Some(pending) => format!("Checkpoint and acknowledge pending policy revision {pending}."),
        None => "Continue your active claim and record a checkpoint before the next side effect.".into(),
    };
    json!({
        "tool": "work_checkpoint",
        "kind": "command",
        "requires_claim_token": true,
        "reason": reason,
        "arguments": {"project_id": i.project_id, "attempt_id": active.id, "expected_revision": active.revision}
    })
}

pub(super) fn triage_action(
    i: &TriageStateInput<'_>,
    action: &str,
    reason: &str,
    extra_reason: Option<&str>,
) -> Value {
    let mut args = json!({"project_id": i.project_id, "triage_id": i.triage_id, "action": action, "expected_revision": i.triage_revision});
    if let Some(r) = extra_reason {
        args["reason"] = json!(r);
    }
    json!({"tool": "triage_orchestrate", "kind": "command", "reason": reason, "arguments": args})
}

pub(super) fn note_ack_actions(project_id: &str, missed_notes: &[Value]) -> Vec<Value> {
    missed_notes
        .iter()
        .take(5)
        .filter_map(|note| {
            let delivery_id = note["delivery_id"].as_str()?;
            Some(json!({
                "tool": "message_ack",
                "kind": "command",
                "reason": "Acknowledge missed note explicitly after reading it.",
                "arguments": {"project_id": project_id, "delivery_id": delivery_id}
            }))
        })
        .collect()
}

pub(in super::super) fn holder_view(a: &AttemptSnapshot, caller_session: &str) -> Value {
    json!({
        "attempt_id": a.id, "attempt_revision": a.revision,
        "session_id": a.session_id, "principal": a.principal, "handler_display": a.handler_display,
        "phase": a.phase, "state": a.state, "authorization_generation": a.generation,
        "started_at": a.started_at, "ended_at": a.ended_at,
        "is_caller": a.session_id.as_deref() == Some(caller_session)
    })
}
