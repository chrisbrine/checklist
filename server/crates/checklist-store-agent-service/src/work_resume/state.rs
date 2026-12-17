//! State classification, safe recovery argument builders, and credential redaction (`work_resume`, CL-645).

mod actions;

pub(super) use actions::holder_view;
use actions::{
    continuation_action, note_ack_actions, recover_action, returned_claim_action, takeover_action,
    triage_action, unclaimed_ticket_action,
};
use serde_json::Value;

#[derive(Clone, Debug)]
pub(super) struct AttemptSnapshot {
    pub id: String,
    pub revision: i64,
    pub phase: String,
    pub state: String,
    pub session_id: Option<String>,
    pub principal: Option<String>,
    pub handler_display: Option<String>,
    pub generation: Option<i64>,
    pub incarnation: Option<uuid::Uuid>,
    pub authority_epoch: Option<i64>,
    pub policy_revision: Option<i64>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub details: Value,
}

pub(super) struct TicketStateInput<'a> {
    pub project_id: &'a str,
    pub task_id: &'a str,
    pub task_key: &'a str,
    pub task_revision: i64,
    pub status_category: &'a str,
    pub readiness: &'a str,
    pub archived: bool,
    pub trashed: bool,
    pub assigned_owner: bool,
    pub superseded: bool,
    pub policy_revision: i64,
    pub prereqs_satisfied: bool,
    pub open_findings: i64,
    pub caller_session: &'a str,
    pub caller_generation: i64,
    pub caller_epoch: i64,
    pub incarnation: uuid::Uuid,
    pub active: Option<&'a AttemptSnapshot>,
    pub requested: Option<&'a AttemptSnapshot>,
    pub previous: Option<&'a AttemptSnapshot>,
    pub missed_notes: &'a [Value],
}

pub(super) struct TriageStateInput<'a> {
    pub project_id: &'a str,
    pub triage_id: &'a str,
    pub triage_revision: i64,
    pub archived: bool,
    pub open_members: usize,
    pub total_members: usize,
    pub caller_session: &'a str,
    pub caller_generation: i64,
    pub active_session: Option<&'a str>,
    pub active_generation: Option<i64>,
    pub active_state: Option<&'a str>,
    pub connection_current: bool,
    pub had_previous: bool,
    pub missed_notes: &'a [Value],
}

pub(super) struct Classification {
    pub resume_state: &'static str,
    pub summary: String,
    pub next_permitted_action: Value,
    pub recovery_actions: Vec<Value>,
}

pub(super) fn classify_ticket(i: &TicketStateInput<'_>) -> Classification {
    if i.archived || matches!(i.status_category, "done" | "canceled") {
        return Classification {
            resume_state: "completed",
            summary: format!(
                "{} is already {}. Do not repeat completed work.",
                i.task_key, i.status_category
            ),
            next_permitted_action: Value::Null,
            recovery_actions: Vec::new(),
        };
    }
    let mut recovery = note_ack_actions(i.project_id, i.missed_notes);
    if let Some(active) = i.active {
        return classify_active_ticket(i, active, recovery);
    }
    let reference = i.requested.or(i.previous);
    let state = match reference.map(|a| a.state.as_str()) {
        Some("recovered" | "expired" | "abandoned" | "timed_out") => "expired_attempt",
        Some("released" | "returned" | "handed_off" | "taken_over") => "returned_claim",
        _ if i.open_findings > 0 || i.status_category == "changes_requested" => "returned_claim",
        _ => "unclaimed",
    };
    let next = unclaimed_ticket_action(i, state);
    recovery.push(next.clone());
    let summary = match state {
        "expired_attempt" => format!(
            "Prior attempt on {} expired or was recovered; claim fresh before making changes.",
            i.task_key
        ),
        "returned_claim" => format!(
            "Claim on {} was returned or released; re-claim before continuing.",
            i.task_key
        ),
        _ => format!("{} is currently unclaimed.", i.task_key),
    };
    Classification {
        resume_state: state,
        summary,
        next_permitted_action: next,
        recovery_actions: recovery,
    }
}

fn with_action(
    resume_state: &'static str,
    summary: String,
    next: Value,
    mut recovery: Vec<Value>,
) -> Classification {
    recovery.push(next.clone());
    Classification {
        resume_state,
        summary,
        next_permitted_action: next,
        recovery_actions: recovery,
    }
}

fn classify_active_ticket(
    i: &TicketStateInput<'_>,
    active: &AttemptSnapshot,
    mut recovery: Vec<Value>,
) -> Classification {
    let same_store =
        active.incarnation == Some(i.incarnation) && active.authority_epoch == Some(i.caller_epoch);
    let revoked = active.details["policy_authority_revoked"] == true;
    if !same_store || revoked {
        return with_action(
            "expired_attempt",
            format!("Active attempt on {} is expired and cannot continue without recovery.", i.task_key),
            recover_action(i, active),
            recovery,
        );
    }
    if active.session_id.as_deref() != Some(i.caller_session) {
        return with_action(
            "different_holder",
            format!("{} is actively held by a different session; do not mutate without takeover.", i.task_key),
            takeover_action(i, "Explicitly take over active claim from another holder."),
            recovery,
        );
    }
    if active.generation != Some(i.caller_generation) {
        return with_action(
            "changed_generation",
            format!("Your session authorization generation changed since claiming {}; explicit takeover is required.", i.task_key),
            takeover_action(i, "Recover claim after session authorization generation changed."),
            recovery,
        );
    }
    if active.phase == "implementation" && !active.details["returned_from_review_id"].is_null() {
        return with_action(
            "returned_claim",
            format!("Active implementation attempt on {} was returned from review; re-claim before continuing.", i.task_key),
            returned_claim_action(i, &active.phase),
            recovery,
        );
    }
    if let Some(req) = i.requested
        && req.id != active.id
    {
        return classify_replaced_requested(i, req, active, recovery);
    }
    let next = continuation_action(i, active);
    recovery.push(takeover_action(i, "Recover lost claim_token for active attempt"));
    Classification {
        resume_state: "valid_continuation",
        summary: format!("Your session holds a valid active {} claim on {}.", active.phase, i.task_key),
        next_permitted_action: next,
        recovery_actions: recovery,
    }
}

fn classify_replaced_requested(
    i: &TicketStateInput<'_>,
    req: &AttemptSnapshot,
    active: &AttemptSnapshot,
    mut recovery: Vec<Value>,
) -> Classification {
    let state = match req.state.as_str() {
        "recovered" | "expired" | "abandoned" | "timed_out" => "expired_attempt",
        _ => "returned_claim",
    };
    let next = continuation_action(i, active);
    recovery.push(next.clone());
    Classification {
        resume_state: state,
        summary: format!(
            "Requested attempt {} ended ({}); active attempt is {}.",
            req.id, req.state, active.id
        ),
        next_permitted_action: next,
        recovery_actions: recovery,
    }
}

pub(super) fn classify_triage(i: &TriageStateInput<'_>) -> Classification {
    if i.archived || (i.total_members > 0 && i.open_members == 0 && i.active_session.is_none()) {
        return Classification {
            resume_state: "completed",
            summary: "Triage is completed or archived; do not repeat completed work.".to_owned(),
            next_permitted_action: Value::Null,
            recovery_actions: Vec::new(),
        };
    }
    let recovery = note_ack_actions(i.project_id, i.missed_notes);
    match i.active_session {
        None => {
            let state = if i.had_previous { "returned_claim" } else { "unclaimed" };
            let next = triage_action(i, "start", "Start orchestrating this Triage before handing out work.", None);
            with_action(state, "Triage has no active orchestrator.".to_owned(), next, recovery)
        }
        Some(holder) => classify_active_triage(i, holder, recovery),
    }
}

fn classify_active_triage(
    i: &TriageStateInput<'_>,
    holder: &str,
    recovery: Vec<Value>,
) -> Classification {
    if holder != i.caller_session {
        let next = triage_action(i, "takeover", "Take over Triage orchestration from another session.", Some("Take over orchestration after interruption"));
        return with_action("different_holder", "A different session currently orchestrates this Triage.".to_owned(), next, recovery);
    }
    if i.active_generation != Some(i.caller_generation) || i.active_state != Some("active") || !i.connection_current {
        let next = triage_action(i, "resume", "Orchestration requires explicit resume after session generation or binding change.", Some("Resume orchestration after interruption"));
        return with_action("orchestrator_resume_required", "Orchestration belongs to your session but requires explicit resume.".to_owned(), next, recovery);
    }
    let (act, reason) = if i.open_members == 0 && i.total_members > 0 {
        ("finish", "All Triage members are complete; finish orchestration.")
    } else {
        ("checkpoint", "Orchestration is current; checkpoint progress or dispatch remaining members.")
    };
    let next = triage_action(i, act, reason, None);
    with_action("valid_continuation", "Your session is the current active orchestrator for this Triage.".to_owned(), next, recovery)
}

#[cfg(test)]
mod tests;
