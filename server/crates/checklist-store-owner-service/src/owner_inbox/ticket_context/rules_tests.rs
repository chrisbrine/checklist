//! Unit tests for pure `task_context` workflow eligibility rules (terminal,
//! draft, blocked, and parked states + shared test fixtures).

use super::*;
use serde_json::json;

pub(super) fn full_worker() -> CallerGrants {
    CallerGrants {
        has_write_binding: true,
        permission: "write".into(),
        roles: json!(["worker"]),
        attested: json!(["full"]),
        owner_capabilities: None,
        agent: json!(["full"]),
        workspace: json!(["full"]),
        machine: json!(["full"]),
        provider: "codex".into(),
    }
}

fn default_policy() -> Value {
    json!({
        "allowed_providers": ["codex", "claude"],
        "roles": {
            "implementer": {"providers": ["codex", "claude"], "preferred_provider": "codex"},
            "reviewer": {"providers": ["codex", "claude"], "preferred_provider": "claude"},
            "coordinator": {"providers": ["codex", "claude"], "preferred_provider": "claude"},
        }
    })
}

pub(super) fn base_input() -> TicketEligibilityInput {
    TicketEligibilityInput {
        project_id: "proj".into(),
        task_id: "task".into(),
        project_archived: false,
        agent_rule_changes_allowed: true,
        policy_revision: 3,
        effective_policy: default_policy(),
        task_revision: 5,
        acceptance_revision: 2,
        direction_cursor: Some("cursor-1".into()),
        direction_cursor_required: false,
        status_category: "queued".into(),
        readiness: "ready".into(),
        brief_non_empty: true,
        has_epic: true,
        archived: false,
        trashed: false,
        purged: false,
        superseded: false,
        assigned_to_human: false,
        prerequisites_satisfied: true,
        active_verification: false,
        current_manifest_id: None,
        queued_status_exists: true,
        active_status_exists: true,
        review_status_exists: true,
        retirement_safe: true,
        unresolved_directions: Vec::new(),
        unresolved_direction_count: 0,
        blocking_request_count: 0,
        blocking_findings: Vec::new(),
        blocking_finding_count: 0,
        active_attempt: None,
        open_review_requests: Vec::new(),
        completion: CompletionFacts {
            manifest_matches_current: false,
            manifest_evidence_valid: false,
            required_gates: Vec::new(),
            accepted_verdict_ids: Vec::new(),
            missing_request_gates: Vec::new(),
            has_ticket_source_execution: false,
            done_status_exists: true,
            release_set: None,
        },
        caller: full_worker(),
    }
}

pub(super) fn review_request(state: &str, gate: &str, contributor: bool) -> ReviewRequestFacts {
    ReviewRequestFacts {
        id: "req-1".into(),
        manifest_id: "man-1".into(),
        gate: gate.into(),
        state: state.into(),
        revision: 4,
        current_manifest_match: true,
        gate_in_manifest: true,
        caller_is_contributor: contributor,
    }
}

pub(super) fn active_attempt(phase: &str, holder_is_caller: bool) -> ActiveAttemptFacts {
    ActiveAttemptFacts {
        id: "att-1".into(),
        revision: 2,
        phase: phase.into(),
        owner_held: false,
        holder_is_caller,
        bound_to_caller: holder_is_caller,
        same_store: true,
        has_claim_token: true,
        returned_from_review: false,
        policy_authority_revoked: false,
        has_pending_policy: false,
        pending_policy_revision: None,
        policy_ack_eligible: false,
        policy_checkpoint_recorded: false,
        has_writable_children: false,
        has_active_source_execution: false,
        has_active_file_scopes: false,
        workspace_matches_caller: true,
        review_request_id: (phase == "review").then(|| "req-1".into()),
        manifest_id: (phase == "review").then(|| "man-1".into()),
        gate: (phase == "review").then(|| "review".into()),
        active_review_target_valid: phase == "review",
        caller_is_review_contributor: false,
        draft_ready_for_orchestrator: false,
        draft_submittable_by_caller: false,
    }
}

pub(super) fn assert_decision(
    res: &ContextEligibility,
    role: &str,
    action: &str,
    methods: &[&str],
) {
    let actual: Vec<&str> = res.allowed_actions.iter().map(|a| a.method).collect();
    assert_eq!(
        (
            res.next_responsible_role,
            res.next_action,
            actual.as_slice()
        ),
        (role, action, methods)
    );
}

#[test]
fn terminal_states_never_offer_claim_or_review() {
    type Mutator = fn(&mut TicketEligibilityInput);
    let cases: [Mutator; 6] = [
        |i| i.status_category = "done".into(),
        |i| i.status_category = "canceled".into(),
        |i| i.archived = true,
        |i| i.trashed = true,
        |i| i.superseded = true,
        |i| i.project_archived = true,
    ];
    for mutate in cases {
        let mut input = base_input();
        input.current_manifest_id = Some("man-1".into());
        input.completion.manifest_matches_current = true;
        input.completion.manifest_evidence_valid = true;
        input.prerequisites_satisfied = false;
        input.unresolved_direction_count = 1;
        input.unresolved_directions = vec![("dir-1".into(), 1)];
        input.open_review_requests = vec![review_request("queued", "review", false)];
        mutate(&mut input);
        assert_decision(&evaluate(&input), ROLE_NONE, "none", &[]);
    }
}

#[test]
fn draft_state_separates_role_from_caller_write_access() {
    let mut draft = base_input();
    draft.readiness = "draft".into();
    draft.prerequisites_satisfied = false;
    let res = evaluate(&draft);
    assert_decision(&res, ROLE_IMPLEMENTER, "refine_draft", &["task_edit"]);
    assert_eq!(
        res.allowed_actions[0].arguments["patch"],
        json!({"readiness": "ready"})
    );

    draft.brief_non_empty = false;
    assert!(
        evaluate(&draft).allowed_actions[0]
            .arguments
            .get("patch")
            .is_none()
    );

    draft.caller.permission = "read".into();
    assert_decision(
        &evaluate(&draft),
        ROLE_IMPLEMENTER,
        "await_draft_refinement",
        &[],
    );
}

#[test]
fn blocked_and_parked_states_enforce_guards() {
    let mut prereq = base_input();
    prereq.prerequisites_satisfied = false;
    assert_decision(
        &evaluate(&prereq),
        ROLE_COORDINATOR,
        "wait_for_prerequisites",
        &[],
    );

    let mut blocked = base_input();
    blocked.status_category = "blocked".into();
    assert_decision(
        &evaluate(&blocked),
        ROLE_IMPLEMENTER,
        "claim_work",
        &["work_claim"],
    );

    let mut parked = base_input();
    parked.status_category = "parked".into();
    let res = evaluate(&parked);
    assert_decision(&res, ROLE_COORDINATOR, "parked", &["task_transition"]);
    assert_eq!(res.allowed_actions[0].arguments["action"], "queue");
}
