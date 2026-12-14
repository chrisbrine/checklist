//! Separation between ticket-level `next_responsible_role` and caller-aware `next_action`.

use super::{
    ActiveAttemptFacts, AllowedAction, ROLE_COORDINATOR, ROLE_HOLDER, ROLE_IMPLEMENTER, ROLE_OWNER,
    ROLE_REVIEWER, TicketEligibilityInput, unclaimed_actions::completion_gates_met,
};

pub(super) fn decide(
    input: &TicketEligibilityInput,
    allowed: &[AllowedAction],
) -> (&'static str, &'static str) {
    if input.active_verification {
        return (ROLE_OWNER, "await_human_answer");
    }
    if input.unresolved_direction_count > 0 {
        return decide_pending_direction(input, allowed);
    }
    if input.blocking_request_count > 0 {
        return (ROLE_OWNER, "await_human_answer");
    }
    if let Some(attempt) = &input.active_attempt {
        return decide_active_attempt(attempt, allowed);
    }
    if input.status_category == "parked" {
        return (parked_role(input), "parked");
    }
    decide_unclaimed(input, allowed)
}

fn parked_role(input: &TicketEligibilityInput) -> &'static str {
    if input.assigned_to_human {
        ROLE_OWNER
    } else {
        ROLE_COORDINATOR
    }
}

fn pick<'a>(cond: bool, yes: &'a str, no: &'a str) -> &'a str {
    if cond { yes } else { no }
}

fn decide_pending_direction(
    input: &TicketEligibilityInput,
    allowed: &[AllowedAction],
) -> (&'static str, &'static str) {
    if let Some(attempt) = &input.active_attempt {
        return if attempt.holder_is_caller {
            (ROLE_HOLDER, "address_owner_directions")
        } else {
            non_holder_decision(attempt)
        };
    }
    if input.status_category == "parked" {
        let action = pick(
            has(allowed, "waive_owner_direction"),
            "address_owner_directions",
            "parked",
        );
        return (parked_role(input), action);
    }
    let can_act = has(allowed, "waive_owner_direction")
        || has(allowed, "claim_work")
        || has(allowed, "claim_pending_review");
    let action = pick(can_act, "address_owner_directions", "await_owner_direction");
    (direction_unclaimed_role(input), action)
}

fn direction_unclaimed_role(input: &TicketEligibilityInput) -> &'static str {
    if input.assigned_to_human {
        return ROLE_OWNER;
    }
    if has_queued_agent_review(input) {
        return ROLE_REVIEWER;
    }
    if input.readiness != "ready" {
        return ROLE_IMPLEMENTER;
    }
    if !input.prerequisites_satisfied {
        return ROLE_COORDINATOR;
    }
    if matches!(input.status_category.as_str(), "queued" | "blocked") {
        return ROLE_IMPLEMENTER;
    }
    pick(
        input.agent_rule_changes_allowed,
        ROLE_COORDINATOR,
        ROLE_OWNER,
    )
}

fn decide_active_attempt(
    attempt: &ActiveAttemptFacts,
    allowed: &[AllowedAction],
) -> (&'static str, &'static str) {
    if attempt.draft_ready_for_orchestrator {
        let action = if has(allowed, "submit_review_draft") {
            "submit_review_draft"
        } else {
            pick(
                attempt.holder_is_caller,
                "review_exact_target",
                "held_by_other_worker",
            )
        };
        return (ROLE_COORDINATOR, action);
    }
    if !attempt.holder_is_caller {
        return non_holder_decision(attempt);
    }
    (ROLE_HOLDER, decide_caller_attempt(attempt, allowed))
}

fn decide_caller_attempt(attempt: &ActiveAttemptFacts, allowed: &[AllowedAction]) -> &'static str {
    if attempt.returned_from_review && has(allowed, "resume_returned_claim") {
        return "resume_returned_claim";
    }
    if attempt.pending_policy_revision {
        return choose(allowed, "acknowledge_policy", "await_policy_acknowledgment");
    }
    if attempt.policy_authority_revoked {
        return choose(allowed, "release_claim", "none");
    }
    if attempt.same_store && !attempt.bound_to_caller && has(allowed, "takeover_claim") {
        return "recover_claim";
    }
    pick(
        attempt.phase == "review",
        "review_exact_target",
        "continue_implementation",
    )
}

fn non_holder_decision(attempt: &ActiveAttemptFacts) -> (&'static str, &'static str) {
    if attempt.owner_held {
        (ROLE_OWNER, "await_owner_work")
    } else {
        (ROLE_HOLDER, "held_by_other_worker")
    }
}

fn decide_unclaimed(
    input: &TicketEligibilityInput,
    allowed: &[AllowedAction],
) -> (&'static str, &'static str) {
    if input.readiness != "ready" {
        let role = pick(input.assigned_to_human, ROLE_OWNER, ROLE_IMPLEMENTER);
        return (
            role,
            choose(allowed, "refine_draft", "await_draft_refinement"),
        );
    }
    if !input.prerequisites_satisfied {
        return (ROLE_COORDINATOR, "wait_for_prerequisites");
    }
    if let Some(decision) = decide_unclaimed_findings(input, allowed) {
        return decision;
    }
    if let Some(decision) = decide_unclaimed_review(input, allowed) {
        return decision;
    }
    if input.current_manifest_id.is_some() {
        return decide_unclaimed_manifest(input, allowed);
    }
    decide_unclaimed_pickup(input, allowed)
}

fn decide_unclaimed_findings(
    input: &TicketEligibilityInput,
    allowed: &[AllowedAction],
) -> Option<(&'static str, &'static str)> {
    if input.blocking_finding_count <= 0 {
        return None;
    }
    let role = if input.assigned_to_human && !has_queued_agent_review(input) {
        ROLE_OWNER
    } else if input.status_category == "review" && has_queued_agent_review(input) {
        ROLE_REVIEWER
    } else if matches!(input.status_category.as_str(), "queued" | "blocked") {
        ROLE_IMPLEMENTER
    } else {
        pick(
            input.agent_rule_changes_allowed,
            ROLE_COORDINATOR,
            ROLE_OWNER,
        )
    };
    let can_act = has(allowed, "claim_work")
        || has(allowed, "waive_blocking_finding")
        || has(allowed, "claim_pending_review");
    let action = pick(
        can_act,
        "fix_unresolved_findings",
        "await_finding_resolution",
    );
    Some((role, action))
}

fn decide_unclaimed_review(
    input: &TicketEligibilityInput,
    allowed: &[AllowedAction],
) -> Option<(&'static str, &'static str)> {
    if has_queued_agent_review(input) {
        return Some((
            ROLE_REVIEWER,
            choose(allowed, "claim_pending_review", "await_independent_review"),
        ));
    }
    if has_current_request_state(input, "evidence_requested") {
        return Some((
            ROLE_IMPLEMENTER,
            choose(allowed, "supply_review_evidence", "await_review_evidence"),
        ));
    }
    if has_current_request_state(input, "blocked") {
        return Some((
            ROLE_REVIEWER,
            choose(allowed, "requeue_blocked_review", "await_review_requeue"),
        ));
    }
    has_current_human_gate(input).then_some((ROLE_OWNER, "await_human_approval"))
}

fn decide_unclaimed_manifest(
    input: &TicketEligibilityInput,
    allowed: &[AllowedAction],
) -> (&'static str, &'static str) {
    if input.completion.release_set.is_some() {
        return (
            ROLE_COORDINATOR,
            choose(allowed, "complete_release_set", "await_release_set"),
        );
    }
    if input.completion.has_ticket_source_execution {
        return (ROLE_COORDINATOR, "wait_for_source_execution");
    }
    if completion_gates_met(input) {
        return (
            ROLE_COORDINATOR,
            choose(allowed, "complete_task", "await_completion"),
        );
    }
    if !input.completion.missing_request_gates.is_empty()
        && input.completion.manifest_matches_current
        && input.completion.manifest_evidence_valid
    {
        return (
            ROLE_COORDINATOR,
            pick(
                has(allowed, "request_review"),
                "request_missing_review",
                "await_completion",
            ),
        );
    }
    if has(allowed, "requeue_for_fresh_submission") {
        return (ROLE_COORDINATOR, "requeue_for_fresh_submission");
    }
    if !input.completion.done_status_exists {
        return (ROLE_OWNER, "await_completion");
    }
    decide_unclaimed_pickup(input, allowed)
}

fn decide_unclaimed_pickup(
    input: &TicketEligibilityInput,
    allowed: &[AllowedAction],
) -> (&'static str, &'static str) {
    if input.assigned_to_human {
        return (ROLE_OWNER, "await_owner_work");
    }
    if has(allowed, "claim_work") {
        return (ROLE_IMPLEMENTER, "claim_work");
    }
    if matches!(input.status_category.as_str(), "queued" | "blocked") {
        return (ROLE_IMPLEMENTER, "await_eligible_implementer");
    }
    (ROLE_COORDINATOR, "await_completion")
}

fn has_queued_agent_review(input: &TicketEligibilityInput) -> bool {
    input.completion.manifest_evidence_valid
        && input.open_review_requests.iter().any(|req| {
            req.state == "queued" && req.gate != "human_approval" && req.current_manifest_match
        })
}

fn has_current_request_state(input: &TicketEligibilityInput, state: &str) -> bool {
    input
        .open_review_requests
        .iter()
        .any(|req| req.state == state && req.current_manifest_match && req.gate_in_manifest)
}

fn has_current_human_gate(input: &TicketEligibilityInput) -> bool {
    input.open_review_requests.iter().any(|req| {
        req.gate == "human_approval"
            && req.current_manifest_match
            && matches!(req.state.as_str(), "queued" | "human_pending")
    })
}

fn choose(allowed: &[AllowedAction], action: &'static str, fallback: &'static str) -> &'static str {
    pick(has(allowed, action), action, fallback)
}

fn has(actions: &[AllowedAction], name: &str) -> bool {
    actions.iter().any(|item| item.action == name)
}
