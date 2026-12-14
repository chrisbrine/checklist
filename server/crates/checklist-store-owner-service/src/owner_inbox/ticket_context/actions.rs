//! Authoritative per-command action eligibility for active claims and dispatch.

use super::review_actions::{can_submit_review_draft, submit_review_draft_action};
use super::unclaimed_actions::{collect_unclaimed, push_queue_parked, push_waiver_actions};
use super::{
    ActiveAttemptFacts, AllowedAction, ROLE_HOLDER, ROLE_IMPLEMENTER, ROLE_REVIEWER,
    TicketEligibilityInput,
};
use serde_json::{Value, json};

pub(super) fn collect(input: &TicketEligibilityInput) -> Vec<AllowedAction> {
    let mut actions = Vec::new();
    if input.active_verification {
        push_waiver_actions(input, &mut actions);
        return actions;
    }
    if let Some(attempt) = &input.active_attempt {
        collect_active_attempt(input, attempt, &mut actions);
        push_waiver_actions(input, &mut actions);
        return actions;
    }
    if input.status_category == "parked" {
        push_queue_parked(input, &mut actions);
        push_waiver_actions(input, &mut actions);
        return actions;
    }
    if input.blocking_request_count > 0 {
        push_waiver_actions(input, &mut actions);
        return actions;
    }
    collect_unclaimed(input, &mut actions);
    push_waiver_actions(input, &mut actions);
    actions
}

fn collect_active_attempt(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    actions: &mut Vec<AllowedAction>,
) {
    if attempt.holder_is_caller {
        collect_holder_actions(input, attempt, actions);
    }
    if can_submit_review_draft(input, attempt) {
        actions.push(submit_review_draft_action(input, attempt));
    }
    if can_takeover(input, attempt) {
        actions.push(takeover_action(input, attempt));
    }
}

fn collect_holder_actions(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    actions: &mut Vec<AllowedAction>,
) {
    if can_resume_returned(input, attempt) {
        actions.push(AllowedAction {
            action: "resume_returned_claim",
            method: "work_claim",
            role: ROLE_HOLDER,
            arguments: json!({
                "project_id": input.project_id,
                "task_id": input.task_id,
                "expected_revision": input.task_revision,
                "phase": "implementation",
                "policy_revision": input.policy_revision,
            }),
        });
    }
    if !attempt.has_claim_token
        || !attempt.bound_to_caller
        || !attempt.same_store
        || !input.caller.has_write_binding
    {
        return;
    }
    let role = phase_grant_role(&attempt.phase);
    if input.caller.permits(role, true, "work_checkpoint") {
        actions.push(AllowedAction {
            action: "checkpoint_work",
            method: "work_checkpoint",
            role: ROLE_HOLDER,
            arguments: json!({
                "project_id": input.project_id,
                "attempt_id": attempt.id,
                "expected_revision": attempt.revision,
            }),
        });
    }
    if let Some(pending_rev) = attempt.pending_policy_revision
        && attempt.policy_ack_eligible
        && attempt.policy_checkpoint_recorded
        && !attempt.policy_authority_revoked
        && input.caller.permits(role, true, "policy_acknowledge")
    {
        actions.push(AllowedAction {
            action: "acknowledge_policy",
            method: "policy_acknowledge",
            role: ROLE_HOLDER,
            arguments: json!({
                "project_id": input.project_id,
                "attempt_id": attempt.id,
                "policy_revision": pending_rev,
            }),
        });
    }
    push_holder_finish_actions(input, attempt, role, actions);
}

fn push_holder_finish_actions(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    role: &str,
    actions: &mut Vec<AllowedAction>,
) {
    if attempt.has_writable_children || attempt.has_active_source_execution {
        return;
    }
    let can_advance = !attempt.policy_authority_revoked
        && !attempt.has_pending_policy
        && input.unresolved_direction_count == 0
        && input.blocking_request_count == 0;
    if can_advance && attempt.phase == "implementation" {
        push_submit_work(input, attempt, actions);
    }
    if can_advance && attempt.phase == "review" {
        push_record_review(input, attempt, actions);
    }
    push_release_claim(input, attempt, role, actions);
}

fn push_release_claim(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    role: &str,
    actions: &mut Vec<AllowedAction>,
) {
    let status_ok = if attempt.phase == "review" {
        input.review_status_exists
    } else {
        input.queued_status_exists
    };
    if status_ok && input.caller.permits(role, true, "work_release") {
        actions.push(AllowedAction {
            action: "release_claim",
            method: "work_release",
            role: ROLE_HOLDER,
            arguments: json!({
                "project_id": input.project_id,
                "attempt_id": attempt.id,
            }),
        });
    }
}

fn push_submit_work(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    actions: &mut Vec<AllowedAction>,
) {
    if !input.review_status_exists || !input.caller.permits("worker", true, "work_submit") {
        return;
    }
    let mut args = json!({
        "project_id": input.project_id,
        "attempt_id": attempt.id,
        "expected_revision": input.task_revision,
        "acceptance_revision": input.acceptance_revision,
    });
    attach_direction_cursor(input, &mut args);
    actions.push(AllowedAction {
        action: "submit_work",
        method: "work_submit",
        role: ROLE_HOLDER,
        arguments: args,
    });
}

fn push_record_review(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    actions: &mut Vec<AllowedAction>,
) {
    if !attempt.active_review_target_valid
        || attempt.caller_is_review_contributor
        || !input.caller.policy_allows(&input.effective_policy, true)
    {
        return;
    }
    let (Some(request), Some(manifest), Some(gate)) = (
        attempt.review_request_id.as_deref(),
        attempt.manifest_id.as_deref(),
        attempt.gate.as_deref(),
    ) else {
        return;
    };
    if input.caller.permits("reviewer", true, "review_record") {
        let mut args = json!({
            "project_id": input.project_id,
            "attempt_id": attempt.id,
            "review_request_id": request,
            "target_manifest_id": manifest,
            "gate": gate,
        });
        attach_direction_cursor(input, &mut args);
        actions.push(AllowedAction {
            action: "record_review",
            method: "review_record",
            role: ROLE_HOLDER,
            arguments: args,
        });
    }
}

fn returned_attempt_resumable(attempt: &ActiveAttemptFacts) -> bool {
    attempt.phase == "implementation"
        && attempt.returned_from_review
        && !attempt.has_claim_token
        && attempt.bound_to_caller
        && attempt.same_store
        && !attempt.policy_authority_revoked
        && !attempt.has_pending_policy
}

fn can_resume_returned(input: &TicketEligibilityInput, attempt: &ActiveAttemptFacts) -> bool {
    returned_attempt_resumable(attempt)
        && input.readiness == "ready"
        && input.prerequisites_satisfied
        && !input.assigned_to_human
        && input.caller.has_write_binding
        && input.caller.permits("worker", true, "work_claim")
        && input.caller.policy_allows(&input.effective_policy, false)
}

fn can_takeover(input: &TicketEligibilityInput, attempt: &ActiveAttemptFacts) -> bool {
    if !can_takeover_base(input, attempt) {
        return false;
    }
    if attempt.phase == "review" {
        attempt.active_review_target_valid
            && !attempt.caller_is_review_contributor
            && input.caller.policy_allows(&input.effective_policy, true)
            && input.caller.permits("reviewer", true, "work_takeover")
    } else {
        !input.assigned_to_human
            && input.caller.policy_allows(&input.effective_policy, false)
            && input.caller.permits("worker", true, "work_takeover")
    }
}

fn can_takeover_base(input: &TicketEligibilityInput, attempt: &ActiveAttemptFacts) -> bool {
    let blocked_self_takeover = attempt.holder_is_caller
        && ((attempt.bound_to_caller && (attempt.has_claim_token || attempt.returned_from_review))
            || attempt.policy_authority_revoked
            || (attempt.has_active_file_scopes && !attempt.workspace_matches_caller));
    attempt.same_store
        && !attempt.has_active_source_execution
        && input.caller.has_write_binding
        && !blocked_self_takeover
}

fn takeover_action(input: &TicketEligibilityInput, attempt: &ActiveAttemptFacts) -> AllowedAction {
    let role = if attempt.phase == "review" {
        ROLE_REVIEWER
    } else {
        ROLE_IMPLEMENTER
    };
    let mut args = json!({
        "project_id": input.project_id,
        "task_id": input.task_id,
        "expected_revision": input.task_revision,
        "policy_revision": input.policy_revision,
    });
    if !attempt.holder_is_caller
        && attempt.has_active_file_scopes
        && !attempt.workspace_matches_caller
    {
        args["file_scopes"] = json!([]);
    }
    AllowedAction {
        action: "takeover_claim",
        method: "work_takeover",
        role,
        arguments: args,
    }
}

pub(super) fn phase_grant_role(phase: &str) -> &'static str {
    if phase == "review" {
        "reviewer"
    } else {
        "worker"
    }
}

pub(super) fn attach_direction_cursor(input: &TicketEligibilityInput, args: &mut Value) {
    if input.direction_cursor_required
        && let Some(cursor) = input.direction_cursor.as_deref()
    {
        args["direction_cursor"] = json!(cursor);
    }
}
