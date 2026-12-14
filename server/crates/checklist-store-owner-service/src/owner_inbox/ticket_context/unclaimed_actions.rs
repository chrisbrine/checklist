//! Unclaimed ticket action eligibility (draft, parked, pickup, completion, waivers).

use super::actions::attach_direction_cursor;
use super::review_actions::push_review_actions;
use super::{
    AllowedAction, ROLE_COORDINATOR, ROLE_IMPLEMENTER, ReleaseSetFacts, TicketEligibilityInput,
};
use serde_json::json;

pub(super) fn collect_unclaimed(input: &TicketEligibilityInput, actions: &mut Vec<AllowedAction>) {
    if input.readiness != "ready" {
        push_refine_draft(input, actions);
        return;
    }
    if can_claim_implementation(input) {
        actions.push(AllowedAction {
            action: "claim_work",
            method: "work_claim",
            role: ROLE_IMPLEMENTER,
            arguments: json!({
                "project_id": input.project_id,
                "task_id": input.task_id,
                "expected_revision": input.task_revision,
                "phase": "implementation",
                "policy_revision": input.policy_revision,
            }),
        });
    }
    push_review_actions(input, actions);
    push_completion_actions(input, actions);
}

pub(super) fn push_queue_parked(input: &TicketEligibilityInput, actions: &mut Vec<AllowedAction>) {
    if !input.retirement_safe
        || !input.queued_status_exists
        || !input.caller.permits("worker", true, "task_transition")
    {
        return;
    }
    actions.push(AllowedAction {
        action: "queue_parked",
        method: "task_transition",
        role: ROLE_COORDINATOR,
        arguments: json!({
            "project_id": input.project_id,
            "task_id": input.task_id,
            "expected_revision": input.task_revision,
            "action": "queue",
        }),
    });
}

pub(super) fn push_waiver_actions(
    input: &TicketEligibilityInput,
    actions: &mut Vec<AllowedAction>,
) {
    if !input.agent_rule_changes_allowed {
        return;
    }
    if let Some((message_id, revision)) = input.unresolved_directions.first()
        && input.caller.permits("worker", true, "direction_waive")
    {
        actions.push(AllowedAction {
            action: "waive_owner_direction",
            method: "direction_waive",
            role: ROLE_COORDINATOR,
            arguments: json!({
                "project_id": input.project_id,
                "message_id": message_id,
                "expected_revision": revision,
            }),
        });
    }
    let may_waive_finding = input.caller.has_write_binding
        && (input.caller.permits("worker", true, "finding_waive")
            || input.caller.permits("reviewer", true, "finding_waive"));
    if let Some((finding_id, revision)) = input.blocking_findings.first()
        && may_waive_finding
    {
        actions.push(AllowedAction {
            action: "waive_blocking_finding",
            method: "finding_waive",
            role: ROLE_COORDINATOR,
            arguments: json!({
                "project_id": input.project_id,
                "finding_id": finding_id,
                "expected_revision": revision,
            }),
        });
    }
}

pub(super) fn completion_gates_met(input: &TicketEligibilityInput) -> bool {
    input.readiness == "ready"
        && input.current_manifest_id.is_some()
        && input.completion.release_set.is_none()
        && input.completion.manifest_matches_current
        && input.completion.manifest_evidence_valid
        && !input.completion.has_ticket_source_execution
        && input.blocking_request_count == 0
        && input.prerequisites_satisfied
        && input.unresolved_direction_count == 0
        && input.blocking_finding_count == 0
        && input.completion.accepted_verdict_ids.len() == input.completion.required_gates.len()
        && input.completion.done_status_exists
}

fn push_refine_draft(input: &TicketEligibilityInput, actions: &mut Vec<AllowedAction>) {
    if !input.has_epic || !input.caller.permits("worker", true, "task_edit") {
        return;
    }
    let mut args = json!({
        "project_id": input.project_id,
        "task_id": input.task_id,
        "expected_revision": input.task_revision,
    });
    if input.brief_non_empty {
        args["patch"] = json!({"readiness": "ready"});
    }
    actions.push(AllowedAction {
        action: "refine_draft",
        method: "task_edit",
        role: ROLE_IMPLEMENTER,
        arguments: args,
    });
}

fn push_completion_actions(input: &TicketEligibilityInput, actions: &mut Vec<AllowedAction>) {
    if let Some(release_set) = &input.completion.release_set {
        push_release_set_complete(input, release_set, actions);
        return;
    }
    if can_complete_task(input) {
        let Some(manifest) = input.current_manifest_id.as_deref() else {
            return;
        };
        let mut args = json!({
            "project_id": input.project_id,
            "task_id": input.task_id,
            "expected_revision": input.task_revision,
            "current_manifest_id": manifest,
            "accepted_verdict_ids": input.completion.accepted_verdict_ids,
        });
        attach_direction_cursor(input, &mut args);
        actions.push(AllowedAction {
            action: "complete_task",
            method: "task_complete",
            role: ROLE_COORDINATOR,
            arguments: args,
        });
        return;
    }
    push_stale_review_requeue(input, actions);
}

fn push_release_set_complete(
    input: &TicketEligibilityInput,
    release_set: &ReleaseSetFacts,
    actions: &mut Vec<AllowedAction>,
) {
    if !release_set.all_members_ready
        || !input.caller.has_write_binding
        || !input.caller.permits("worker", true, "release_set_complete")
    {
        return;
    }
    let mut args = json!({
        "project_id": input.project_id,
        "release_set": release_set.name,
        "expected_task_revisions": release_set.expected_task_revisions,
    });
    if release_set.single_member
        && input.direction_cursor_required
        && let Some(cursor) = input.direction_cursor.as_deref()
    {
        args["direction_cursors"] = json!({ input.task_id.as_str(): cursor });
    }
    actions.push(AllowedAction {
        action: "complete_release_set",
        method: "release_set_complete",
        role: ROLE_COORDINATOR,
        arguments: args,
    });
}

fn push_stale_review_requeue(input: &TicketEligibilityInput, actions: &mut Vec<AllowedAction>) {
    if input.status_category != "review"
        || input.current_manifest_id.is_none()
        || (input.completion.manifest_matches_current && input.completion.manifest_evidence_valid)
        || !input.retirement_safe
        || !input.queued_status_exists
        || !input.caller.permits("worker", true, "task_transition")
    {
        return;
    }
    actions.push(AllowedAction {
        action: "requeue_for_fresh_submission",
        method: "task_transition",
        role: ROLE_COORDINATOR,
        arguments: json!({
            "project_id": input.project_id,
            "task_id": input.task_id,
            "expected_revision": input.task_revision,
            "action": "queue",
        }),
    });
}

fn can_claim_implementation(input: &TicketEligibilityInput) -> bool {
    input.prerequisites_satisfied
        && !input.assigned_to_human
        && matches!(input.status_category.as_str(), "queued" | "blocked")
        && input.active_status_exists
        && input.caller.has_write_binding
        && input.caller.permits("worker", true, "work_claim")
        && input.caller.policy_allows(&input.effective_policy, false)
}

fn can_complete_task(input: &TicketEligibilityInput) -> bool {
    completion_gates_met(input)
        && input.caller.has_write_binding
        && input.caller.permits("worker", true, "task_complete")
}
