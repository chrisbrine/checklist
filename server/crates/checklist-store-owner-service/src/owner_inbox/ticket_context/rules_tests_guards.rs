//! Unit tests for pure `task_context` workflow eligibility guards (human
//! assignment, held-by-other, contributor exclusion, owner directions,
//! completion/release sets, review drafts, and manifest evidence).

use super::tests::{active_attempt, assert_decision, base_input, review_request};
use super::*;
use checklist_domain::identity::Digest;
use serde_json::json;

#[test]
fn human_assigned_and_held_by_other_enforce_guards() {
    let mut human = base_input();
    human.assigned_to_human = true;
    assert_decision(&evaluate(&human), ROLE_OWNER, "await_owner_work", &[]);

    let mut held_other = base_input();
    held_other.status_category = "active".into();
    held_other.active_attempt = Some(active_attempt("implementation", false));
    assert_decision(
        &evaluate(&held_other),
        ROLE_HOLDER,
        "held_by_other_worker",
        &["work_takeover"],
    );

    held_other
        .active_attempt
        .as_mut()
        .unwrap()
        .has_active_source_execution = true;
    assert_decision(
        &evaluate(&held_other),
        ROLE_HOLDER,
        "held_by_other_worker",
        &[],
    );
}

#[test]
fn contributor_exclusion_separates_prepare_from_review_claim() {
    let mut input = base_input();
    input.status_category = "review".into();
    input.current_manifest_id = Some("man-1".into());
    input.completion.manifest_matches_current = true;
    input.completion.manifest_evidence_valid = true;
    input.completion.required_gates = vec!["review".into()];
    input.open_review_requests = vec![review_request("queued", "review", true)];
    assert_decision(
        &evaluate(&input),
        ROLE_REVIEWER,
        "await_independent_review",
        &["review_prepare"],
    );

    input.open_review_requests[0].caller_is_contributor = false;
    let indep = evaluate(&input);
    assert_decision(
        &indep,
        ROLE_REVIEWER,
        "claim_pending_review",
        &["work_claim"],
    );
    assert_eq!(indep.allowed_actions[0].arguments["phase"], "review");
}

#[test]
fn pending_owner_direction_blocks_submit_and_respects_rule_changes() {
    let mut held = base_input();
    held.status_category = "active".into();
    held.active_attempt = Some(active_attempt("implementation", true));
    held.unresolved_direction_count = 1;
    held.unresolved_directions = vec![("dir-1".into(), 2)];
    assert_decision(
        &evaluate(&held),
        ROLE_HOLDER,
        "address_owner_directions",
        &["work_checkpoint", "work_release", "direction_waive"],
    );

    held.agent_rule_changes_allowed = false;
    assert_decision(
        &evaluate(&held),
        ROLE_HOLDER,
        "address_owner_directions",
        &["work_checkpoint", "work_release"],
    );

    let mut unclaimed = base_input();
    unclaimed.status_category = "review".into();
    unclaimed.agent_rule_changes_allowed = false;
    unclaimed.unresolved_direction_count = 1;
    unclaimed.unresolved_directions = vec![("dir-1".into(), 2)];
    assert_decision(
        &evaluate(&unclaimed),
        ROLE_OWNER,
        "await_owner_direction",
        &[],
    );
}

#[test]
fn completion_release_set_and_draft_submit_follow_guards() {
    let mut ready = base_input();
    ready.status_category = "review".into();
    ready.current_manifest_id = Some("man-1".into());
    ready.direction_cursor_required = true;
    ready.completion.manifest_matches_current = true;
    ready.completion.manifest_evidence_valid = true;
    ready.completion.required_gates = vec!["review".into()];
    ready.completion.accepted_verdict_ids = vec!["rev-1".into()];
    let res = evaluate(&ready);
    assert_decision(&res, ROLE_COORDINATOR, "complete_task", &["task_complete"]);
    assert_eq!(
        res.allowed_actions[0].arguments["direction_cursor"],
        "cursor-1"
    );

    let mut revisions = Map::new();
    revisions.insert("task".into(), json!(5));
    ready.completion.release_set = Some(ReleaseSetFacts {
        name: "r1".into(),
        all_members_ready: false,
        expected_task_revisions: revisions.clone(),
    });
    assert_decision(
        &evaluate(&ready),
        ROLE_COORDINATOR,
        "await_release_set",
        &[],
    );

    revisions.insert("task-2".into(), json!(3));
    ready.completion.release_set = Some(ReleaseSetFacts {
        name: "r1".into(),
        all_members_ready: true,
        expected_task_revisions: revisions,
    });
    let rel = evaluate(&ready);
    assert_decision(
        &rel,
        ROLE_COORDINATOR,
        "complete_release_set",
        &["release_set_complete"],
    );
    assert_eq!(
        rel.allowed_actions[0].arguments["direction_cursors"],
        json!({"task": "cursor-1"})
    );
}

#[test]
fn review_draft_submit_and_manifest_evidence_validation_enforce_guards() {
    let mut draft = base_input();
    draft.status_category = "review".into();
    let mut att = active_attempt("review", false);
    att.draft_ready_for_orchestrator = true;
    att.draft_submittable_by_caller = true;
    draft.active_attempt = Some(att);
    assert_decision(
        &evaluate(&draft),
        ROLE_COORDINATOR,
        "submit_review_draft",
        &["review_draft_submit", "work_takeover"],
    );

    let text = "Approved plan";
    let decision = json!({
        "kind": "decision",
        "artifact_refs": [],
        "decision": {"text": text, "sha256": Digest::hash(text.as_bytes())},
    });
    let digest = Digest::canonical(&decision).unwrap();
    let bad_art = json!({"kind": "artifact", "artifact_refs": []});
    let bad_digest = Digest::canonical(&bad_art).unwrap();
    assert_eq!(
        (
            manifest_valid(Some(&digest.to_string()), &decision),
            manifest_valid(Some(&"0".repeat(64)), &decision),
            manifest_valid(Some(&bad_digest.to_string()), &bad_art),
        ),
        (true, false, false)
    );
}

#[test]
fn tokenless_returned_and_recovered_claims_enforce_token_guards() {
    let mut input = base_input();
    input.status_category = "active".into();
    let mut att = active_attempt("implementation", true);
    att.has_claim_token = false;
    att.returned_from_review = true;
    input.active_attempt = Some(att);
    assert_decision(
        &evaluate(&input),
        ROLE_HOLDER,
        "resume_returned_claim",
        &["work_claim"],
    );

    input.active_attempt.as_mut().unwrap().has_claim_token = true;
    assert_decision(
        &evaluate(&input),
        ROLE_HOLDER,
        "continue_implementation",
        &["work_checkpoint", "work_submit", "work_release"],
    );

    let att = input.active_attempt.as_mut().unwrap();
    att.has_claim_token = false;
    att.returned_from_review = true;
    att.has_pending_policy = true;
    assert_decision(
        &evaluate(&input),
        ROLE_HOLDER,
        "recover_claim",
        &["work_takeover"],
    );

    let att = input.active_attempt.as_mut().unwrap();
    att.returned_from_review = false;
    att.has_pending_policy = false;
    assert_decision(
        &evaluate(&input),
        ROLE_HOLDER,
        "recover_claim",
        &["work_takeover"],
    );
}

#[test]
fn pending_policy_draft_release_and_cross_workspace_takeover_enforce_guards() {
    let mut input = base_input();
    input.status_category = "active".into();
    input.policy_revision = 9;
    let mut att = active_attempt("implementation", true);
    att.has_pending_policy = true;
    att.pending_policy_revision = Some(4);
    att.policy_ack_eligible = true;
    input.active_attempt = Some(att);
    assert_decision(
        &evaluate(&input),
        ROLE_HOLDER,
        "checkpoint_work",
        &["work_checkpoint", "work_release"],
    );

    input
        .active_attempt
        .as_mut()
        .unwrap()
        .policy_checkpoint_recorded = true;
    let ack = evaluate(&input);
    assert_decision(
        &ack,
        ROLE_HOLDER,
        "acknowledge_policy",
        &["work_checkpoint", "policy_acknowledge", "work_release"],
    );
    assert!(
        ack.allowed_actions[1]
            .arguments
            .get("policy_revision")
            .is_none()
    );

    input.queued_status_exists = false;
    assert_decision(
        &evaluate(&input),
        ROLE_HOLDER,
        "acknowledge_policy",
        &["work_checkpoint", "policy_acknowledge"],
    );
    input.active_attempt.as_mut().unwrap().policy_ack_eligible = false;
    assert_decision(
        &evaluate(&input),
        ROLE_HOLDER,
        "await_policy_acknowledgment",
        &["work_checkpoint"],
    );
}

#[test]
fn draft_blocker_and_cross_workspace_takeover_include_file_scopes() {
    let mut draft = base_input();
    draft.status_category = "review".into();
    let mut rev = active_attempt("review", false);
    rev.draft_ready_for_orchestrator = true;
    rev.draft_submittable_by_caller = true;
    rev.has_writable_children = true;
    rev.has_active_file_scopes = true;
    rev.workspace_matches_caller = false;
    draft.active_attempt = Some(rev);
    let res = evaluate(&draft);
    assert_decision(
        &res,
        ROLE_HOLDER,
        "held_by_other_worker",
        &["work_takeover"],
    );
    assert_eq!(res.allowed_actions[0].arguments["file_scopes"], json!([]));
}
