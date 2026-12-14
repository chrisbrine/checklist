//! Active-attempt next-action decisions for worker `task_context`.

use super::super::actions::phase_grant_role;
use super::{
    ActiveAttemptFacts, AllowedAction, ROLE_COORDINATOR, ROLE_HOLDER, ROLE_OWNER,
    TicketEligibilityInput, choose, has, pick,
};

pub(super) fn decide_active_attempt(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    allowed: &[AllowedAction],
) -> (&'static str, &'static str) {
    if attempt.draft_ready_for_orchestrator
        && !attempt.has_writable_children
        && !attempt.has_active_source_execution
    {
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
    (ROLE_HOLDER, decide_caller_attempt(input, attempt, allowed))
}

pub(super) fn non_holder_decision(attempt: &ActiveAttemptFacts) -> (&'static str, &'static str) {
    if attempt.owner_held {
        (ROLE_OWNER, "await_owner_work")
    } else {
        (ROLE_HOLDER, "held_by_other_worker")
    }
}

fn decide_caller_attempt(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    allowed: &[AllowedAction],
) -> &'static str {
    if attempt.returned_from_review
        && !attempt.has_claim_token
        && has(allowed, "resume_returned_claim")
    {
        return "resume_returned_claim";
    }
    if attempt.policy_authority_revoked {
        return choose(allowed, "release_claim", "none");
    }
    if attempt.same_store
        && (!attempt.bound_to_caller || !attempt.has_claim_token)
        && has(allowed, "takeover_claim")
    {
        return "recover_claim";
    }
    if attempt.has_pending_policy {
        return decide_pending_policy(input, attempt, allowed);
    }
    if !attempt.has_claim_token {
        return "none";
    }
    pick(
        attempt.phase == "review",
        "review_exact_target",
        "continue_implementation",
    )
}

fn decide_pending_policy(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
    allowed: &[AllowedAction],
) -> &'static str {
    if has(allowed, "acknowledge_policy") {
        return "acknowledge_policy";
    }
    let role = phase_grant_role(&attempt.phase);
    if attempt.policy_ack_eligible
        && !attempt.policy_checkpoint_recorded
        && has(allowed, "checkpoint_work")
        && input.caller.permits(role, true, "policy_acknowledge")
    {
        return "checkpoint_work";
    }
    "await_policy_acknowledgment"
}
