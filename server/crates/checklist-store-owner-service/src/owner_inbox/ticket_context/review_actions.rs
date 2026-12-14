//! Review-request action eligibility matching `work_claim(review)`,
//! `review_prepare`, and `review_request` guards.

use super::{
    AllowedAction, ROLE_COORDINATOR, ROLE_IMPLEMENTER, ROLE_REVIEWER, ReviewRequestFacts,
    TicketEligibilityInput, preferred_reviewer_provider,
};
use serde_json::json;

pub(super) fn push_review_actions(
    input: &TicketEligibilityInput,
    actions: &mut Vec<AllowedAction>,
) {
    let provider = preferred_reviewer_provider(&input.effective_policy);
    for request in &input.open_review_requests {
        if can_claim_review(input, request) {
            actions.push(claim_review_action(input, request));
        } else if let Some(provider) = provider.as_deref()
            && can_prepare_review(input, request)
        {
            actions.push(prepare_review_action(input, request, provider));
        }
        if can_supersede_review_request(input, request) {
            actions.push(supersede_review_action(input, request));
        }
    }
    push_missing_review_requests(input, actions);
}

fn push_missing_review_requests(input: &TicketEligibilityInput, actions: &mut Vec<AllowedAction>) {
    let Some(manifest) = input.current_manifest_id.as_deref() else {
        return;
    };
    if !input.completion.manifest_matches_current
        || !input.completion.manifest_evidence_valid
        || !input.review_status_exists
        || !input.caller.has_write_binding
        || !input.caller.permits("worker", true, "review_request")
    {
        return;
    }
    for gate in &input.completion.missing_request_gates {
        actions.push(AllowedAction {
            action: "request_review",
            method: "review_request",
            role: ROLE_COORDINATOR,
            arguments: json!({
                "project_id": input.project_id,
                "task_id": input.task_id,
                "expected_revision": input.task_revision,
                "target_manifest_id": manifest,
                "gate": gate,
            }),
        });
    }
}

fn can_claim_review(input: &TicketEligibilityInput, request: &ReviewRequestFacts) -> bool {
    input.prerequisites_satisfied
        && request.state == "queued"
        && request.gate != "human_approval"
        && request.current_manifest_match
        && input.completion.manifest_evidence_valid
        && !request.caller_is_contributor
        && input.review_status_exists
        && input.caller.has_write_binding
        && input.caller.permits("reviewer", true, "work_claim")
        && input.caller.policy_allows(&input.effective_policy, true)
}

fn can_prepare_review(input: &TicketEligibilityInput, request: &ReviewRequestFacts) -> bool {
    input.prerequisites_satisfied
        && request.state == "queued"
        && request.gate != "human_approval"
        && request.current_manifest_match
        && input.completion.manifest_evidence_valid
        && input.caller.has_write_binding
        && (input.caller.permits("worker", false, "review_prepare")
            || input.caller.permits("reviewer", false, "review_prepare"))
}

fn can_supersede_review_request(
    input: &TicketEligibilityInput,
    request: &ReviewRequestFacts,
) -> bool {
    matches!(request.state.as_str(), "evidence_requested" | "blocked")
        && request.current_manifest_match
        && request.gate_in_manifest
        && input.completion.manifest_evidence_valid
        && input.review_status_exists
        && input.caller.has_write_binding
        && input.caller.permits("worker", true, "review_request")
}

fn claim_review_action(
    input: &TicketEligibilityInput,
    request: &ReviewRequestFacts,
) -> AllowedAction {
    AllowedAction {
        action: "claim_pending_review",
        method: "work_claim",
        role: ROLE_REVIEWER,
        arguments: json!({
            "project_id": input.project_id,
            "task_id": input.task_id,
            "expected_revision": input.task_revision,
            "phase": "review",
            "review_request_id": request.id,
            "target_manifest_id": request.manifest_id,
            "gate": request.gate,
            "policy_revision": input.policy_revision,
        }),
    }
}

fn prepare_review_action(
    input: &TicketEligibilityInput,
    request: &ReviewRequestFacts,
    provider: &str,
) -> AllowedAction {
    AllowedAction {
        action: "prepare_independent_review",
        method: "review_prepare",
        role: ROLE_COORDINATOR,
        arguments: json!({
            "project_id": input.project_id,
            "task_id": input.task_id,
            "review_request_id": request.id,
            "target_manifest_id": request.manifest_id,
            "gate": request.gate,
            "provider": provider,
            "expected_revision": request.revision,
        }),
    }
}

fn supersede_review_action(
    input: &TicketEligibilityInput,
    request: &ReviewRequestFacts,
) -> AllowedAction {
    let (action, role) = if request.state == "evidence_requested" {
        ("supply_review_evidence", ROLE_IMPLEMENTER)
    } else {
        ("requeue_blocked_review", ROLE_REVIEWER)
    };
    AllowedAction {
        action,
        method: "review_request",
        role,
        arguments: json!({
            "project_id": input.project_id,
            "task_id": input.task_id,
            "expected_revision": input.task_revision,
            "target_manifest_id": request.manifest_id,
            "gate": request.gate,
            "supersedes_request_id": request.id,
        }),
    }
}
