//! Review-request action eligibility matching `work_claim(review)`,
//! `review_prepare`, and `review_request` guards.

use super::actions::attach_direction_cursor;
use super::{
    ActiveAttemptFacts, AllowedAction, ROLE_COORDINATOR, ROLE_IMPLEMENTER, ROLE_REVIEWER,
    ReviewRequestFacts, TicketEligibilityInput, preferred_reviewer_provider,
};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};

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

pub(super) fn can_submit_review_draft(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
) -> bool {
    attempt.draft_submittable_by_caller
        && !attempt.has_writable_children
        && !attempt.has_active_source_execution
        && input.unresolved_direction_count == 0
        && input.caller.has_write_binding
        && input.caller.permits("worker", true, "review_draft_submit")
}

pub(super) fn submit_review_draft_action(
    input: &TicketEligibilityInput,
    attempt: &ActiveAttemptFacts,
) -> AllowedAction {
    let mut args = json!({
        "project_id": input.project_id,
        "task_id": input.task_id,
        "attempt_id": attempt.id,
        "expected_revision": attempt.revision,
    });
    attach_direction_cursor(input, &mut args);
    AllowedAction {
        action: "submit_review_draft",
        method: "review_draft_submit",
        role: ROLE_COORDINATOR,
        arguments: args,
    }
}

pub(in super::super) fn manifest_valid(digest_hex: Option<&str>, evidence: &Value) -> bool {
    decode_hex_32(digest_hex).is_some_and(|digest| manifest_evidence_valid(&digest, evidence))
}

fn decode_hex_32(hex: Option<&str>) -> Option<[u8; 32]> {
    let hex = hex?;
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (idx, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&hex[idx * 2..idx * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn manifest_evidence_valid(digest: &[u8], evidence: &Value) -> bool {
    let Ok(calculated) = Digest::canonical(evidence) else {
        return false;
    };
    if digest != calculated.as_bytes() {
        return false;
    }
    let Some(artifacts) = optional_array(evidence, "artifact_refs", 1_000) else {
        return false;
    };
    if !acceptance_evidence_shape_valid(evidence) {
        return false;
    }
    match evidence["kind"].as_str() {
        Some("decision") => artifacts.is_empty() && decision_evidence_valid(evidence),
        Some("source") => true,
        Some("artifact") => !artifacts.is_empty(),
        _ => false,
    }
}

fn optional_array<'a>(value: &'a Value, key: &str, limit: usize) -> Option<&'a [Value]> {
    match value.get(key) {
        None => Some(&[]),
        Some(items) => items
            .as_array()
            .filter(|entries| entries.len() <= limit)
            .map(Vec::as_slice),
    }
}

fn acceptance_evidence_shape_valid(evidence: &Value) -> bool {
    optional_array(evidence, "acceptance_evidence", 1_000).is_some_and(|rows| {
        rows.iter()
            .all(|row| optional_array(row, "evidence_refs", 100).is_some())
    })
}

fn decision_evidence_valid(evidence: &Value) -> bool {
    let Some(text) = evidence["decision"]["text"].as_str() else {
        return false;
    };
    let trimmed = text.trim();
    if trimmed.is_empty() || text.len() > 64_000 {
        return false;
    }
    evidence["decision"]["sha256"] == json!(Digest::hash(trimmed.as_bytes()))
}
