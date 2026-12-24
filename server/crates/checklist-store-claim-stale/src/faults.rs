//! Pure `STALE_CLAIM` and `CLAIM_CONFLICT` fault builders and eligibility predicates (CL-839).

use crate::{StaleAttempt, stale_for_attempt};
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Build a `STALE_CLAIM` fault when no active attempt exists (or a referenced attempt is gone).
pub fn stale_no_active_attempt(ticket: &Value, task: &str, attempt_id: Option<&str>) -> Fault {
    let open = ticket["active_attempt_id"].is_null()
        && matches!(
            ticket["status_category"].as_str(),
            Some("queued" | "blocked")
        );
    let next_step = if open {
        "Inspect work_resume or task_context, then call work_claim with project_id, task_id, and current expected_revision if work should continue."
    } else if !ticket["active_attempt_id"].is_null() {
        "Inspect work_resume or task_context to see the current active attempt and ticket state before taking further action."
    } else {
        "Inspect task_context; this ticket has no active claim open for pickup."
    };
    Fault::Rule(
        "STALE_CLAIM",
        json!({
            "stale_reason": "ended_attempt",
            "task_id": task,
            "attempt_id": attempt_id,
            "attempt_state": "ended",
            "current_attempt_id": ticket["active_attempt_id"],
            "current_revision": ticket["revision"],
            "ticket_status_category": ticket["status_category"],
            "reason": "No matching active attempt exists for this ticket.",
            "next_step": next_step,
        }),
    )
}

/// Build a `STALE_CLAIM` fault when the caller's session authorization generation changed.
pub fn stale_session_generation(ticket: &Value, task: &str, session: &str) -> Fault {
    Fault::Rule(
        "STALE_CLAIM",
        json!({
            "stale_reason": "same_conversation_new_session",
            "same_conversation": true,
            "holder_is_caller": true,
            "holder_session_id": session,
            "task_id": task,
            "current_attempt_id": ticket["active_attempt_id"],
            "current_revision": ticket["revision"],
            "ticket_status_category": ticket["status_category"],
            "recovery_tool": "work_takeover",
            "reason": "Your session authorization generation changed; refresh claim state before continuing.",
            "next_step": "Inspect work_resume and recover your claim with work_takeover using project_id, task_id, current expected_revision, and a reason."
        }),
    )
}

/// Build a `STALE_CLAIM` fault when `expected_attempt_revision` no longer matches.
pub async fn revision_mismatch_fault(
    db: &mut PgConnection,
    ticket: &Value,
    task: &str,
    attempt: &StaleAttempt<'_>,
) -> Result<Fault, Fault> {
    if attempt.state != "active" || !attempt.same_store {
        return stale_for_attempt(db, ticket, task, attempt).await;
    }
    Ok(Fault::Rule(
        "STALE_CLAIM",
        json!({
            "stale_reason": "ended_attempt",
            "task_id": task,
            "attempt_id": attempt.id,
            "attempt_state": attempt.state,
            "current_attempt_id": ticket["active_attempt_id"],
            "current_revision": ticket["revision"],
            "ticket_status_category": ticket["status_category"],
            "reason": "The supplied expected_attempt_revision no longer matches the attempt.",
            "next_step": "Inspect work_resume or task_context to refresh attempt state before retrying."
        }),
    ))
}

/// True when an owner-held attempt matches every precondition for credential rotation.
pub fn matches_owner_attempt(
    (attempt_task, work_task, state, principal, actor_principal): (
        &str,
        &str,
        &str,
        Option<&str>,
        &str,
    ),
    (has_parent, has_session, has_token_verifier, same_store): (bool, bool, bool, bool),
    (attempt_revision, expected_revision): (i64, i64),
) -> bool {
    attempt_task == work_task
        && state == "active"
        && !has_parent
        && !has_session
        && principal == Some(actor_principal)
        && has_token_verifier
        && same_store
        && attempt_revision == expected_revision
}

/// True when a returned implementation attempt can rotate its token in place on `work_claim`.
pub fn can_resume_returned(
    (phase, live_phase, state): (&str, &str, &str),
    (has_parent, same_store, bound_to_caller, has_frozen): (bool, bool, bool, bool),
    (details, args): (&Value, &Value),
) -> bool {
    phase == "implementation"
        && live_phase == phase
        && !has_parent
        && state == "active"
        && same_store
        && !details["returned_from_review_id"].is_null()
        && bound_to_caller
        && args.get("file_scopes").is_none()
        && args.get("lane_scopes").is_none()
        && !has_frozen
}

/// Build a `CLAIM_CONFLICT` fault for a live competing claim with fitting recovery guidance.
pub fn claim_conflict_fault(
    attempt_id: &str,
    holder_session: Option<&str>,
    self_held: bool,
) -> Fault {
    let (recovery, next_step) = if self_held {
        (
            "work_recover",
            "Call work_recover with project_id, task_id, expected_revision, action=\"confirm_stopped_revoke\", observation_refs, file_state_refs, and reason.",
        )
    } else {
        (
            "work_takeover",
            "Call work_takeover with project_id, task_id, current expected_revision, and a reason.",
        )
    };
    Fault::Rule(
        "CLAIM_CONFLICT",
        json!({
            "current_attempt_id": attempt_id,
            "holder_is_caller": self_held,
            "holder_session_id": holder_session,
            "recovery_tool": recovery,
            "next_step": next_step,
        }),
    )
}

/// Classify a credential-recovery mismatch into a structured `STALE_CLAIM` fault.
pub fn credential_stale_fault(
    ticket: &Value,
    task: &str,
    current: &Value,
    revision: Option<i64>,
    state_info: Option<(&str, bool, bool, bool)>,
) -> Fault {
    let stale_reason = match state_info {
        None => "ended_attempt",
        Some((state, same_store, _, _)) if state != "active" || !same_store => "ended_attempt",
        Some((_, _, has_session, same_principal)) if has_session || !same_principal => {
            "another_holder"
        }
        Some(_) => "stale_token",
    };
    Fault::Rule(
        "STALE_CLAIM",
        json!({
            "stale_reason": stale_reason,
            "task_id": task,
            "current_attempt_id": current,
            "current_attempt_revision": revision,
            "current_revision": ticket["revision"],
            "ticket_status_category": ticket["status_category"],
        }),
    )
}
