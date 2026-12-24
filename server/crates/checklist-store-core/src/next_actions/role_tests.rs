//! Unit tests for `active_reviews` template schema fidelity and role-qualified
//! phase authorization on `work_claim`, `work_takeover`, and `work_checkpoint` (CL-722).

use super::scoped_caps;
use crate::next_actions::{CallerCapabilities, enrich_section};
use serde_json::{Value, json};

const WORKFLOW_CAPS: &[&str] = &[
    "my_work",
    "task_context",
    "review_context",
    "work_resume",
    "work_claim",
    "work_checkpoint",
    "work_takeover",
    "review_record",
];

fn missing_pairs(item: &Value) -> Vec<(&str, &str)> {
    item["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["field"].as_str().unwrap(), m["source"].as_str().unwrap()))
        .collect()
}

fn sample_eligible_review() -> Value {
    json!({
        "claim_state": "unclaimed_review",
        "project_id": "p1",
        "task_id": "t-rev",
        "task_revision": 2,
        "review_request_id": "req-1",
        "target_manifest_id": "man-1",
        "gate": "review",
        "next_action": {"tool": "work_claim", "arguments": {"expected_revision": 2, "policy_revision": 1}}
    })
}

fn sample_suggestion() -> Value {
    json!({
        "claim_state": "unclaimed_suggestion",
        "project_id": "p1",
        "task_id": "t-impl",
        "task_revision": 1,
        "next_action": {"tool": "work_claim", "arguments": {"expected_revision": 1, "policy_revision": 1}}
    })
}

#[test]
fn active_review_template_uses_target_manifest_id_and_review_context_cursor() {
    let reviewer = scoped_caps("write", &["reviewer"], WORKFLOW_CAPS);
    let mut revs = vec![json!({
        "claim_state": "active_review",
        "project_id": "p1",
        "task_id": "t-rev",
        "task_revision": 3,
        "attempt_id": "att-rev",
        "phase": "review",
        "review_request_id": "req-1",
        "target_manifest_id": "man-1",
        "gate": "review"
    })];
    enrich_section("active_reviews", &mut revs, &reviewer);
    let item = &revs[0];
    assert_eq!(
        (
            &item["next_read"]["tool"],
            &item["next_action"]["tool"],
            &item["action_template"]["tool"],
            &item["action_template"]["arguments"]["target_manifest_id"],
            item["action_template"]["arguments"]
                .get("manifest_id")
                .is_none(),
            missing_pairs(item),
        ),
        (
            &json!("review_context"),
            &json!("review_context"),
            &json!("review_record"),
            &json!("man-1"),
            true,
            vec![
                ("claim_token", "local_claim_state_or_work_resume"),
                ("verdict", "agent_review_assessment_after_review_context"),
                (
                    "direction_cursor",
                    "review_context.direction_cursor_or_task_context.direction_cursor",
                ),
            ],
        )
    );
}

#[test]
fn worker_only_suppresses_review_claim_and_changed_review_takeover() {
    let worker = scoped_caps("write", &["worker"], WORKFLOW_CAPS);
    let mut eligible = vec![sample_eligible_review()];
    enrich_section("eligible_reviews", &mut eligible, &worker);
    let mut changed_rev = vec![json!({
        "claim_state": "changed_generation",
        "project_id": "p1",
        "task_id": "t-rev",
        "task_revision": 2,
        "attempt_id": "att-rev",
        "phase": "review"
    })];
    enrich_section("active_reviews", &mut changed_rev, &worker);
    let mut sugg = vec![sample_suggestion()];
    enrich_section("eligible_suggestions", &mut sugg, &worker);
    assert_eq!(
        (
            &eligible[0]["next_read"]["tool"],
            &eligible[0]["next_action"]["tool"],
            eligible[0]["action_template"].is_null(),
            &changed_rev[0]["next_read"]["tool"],
            changed_rev[0]["action_template"].is_null(),
            &sugg[0]["next_action"]["tool"],
            &sugg[0]["action_template"]["callable"],
        ),
        (
            &json!("review_context"),
            &json!("review_context"),
            true,
            &json!("work_resume"),
            true,
            &json!("work_claim"),
            &json!(true),
        )
    );
}

#[test]
fn reviewer_only_suppresses_implementation_claims_and_takeovers() {
    let reviewer = scoped_caps("write", &["reviewer"], WORKFLOW_CAPS);
    let mut sugg = vec![sample_suggestion()];
    enrich_section("eligible_suggestions", &mut sugg, &reviewer);
    let mut returned = vec![json!({
        "kind": "returned_review", "project_id": "p1", "task_id": "t-impl", "task_revision": 2
    })];
    enrich_section("returned_reviews", &mut returned, &reviewer);
    let mut changed_impl = vec![json!({
        "claim_state": "changed_generation", "project_id": "p1", "task_id": "t-impl",
        "task_revision": 2, "attempt_id": "att-1", "phase": "implementation"
    })];
    enrich_section("active_claims", &mut changed_impl, &reviewer);
    let mut rev_req = vec![sample_eligible_review()];
    enrich_section("eligible_reviews", &mut rev_req, &reviewer);
    assert_eq!(
        (
            &sugg[0]["next_action"]["tool"],
            sugg[0]["action_template"].is_null(),
            returned[0]["action_template"].is_null(),
            changed_impl[0]["action_template"].is_null(),
            &rev_req[0]["next_action"]["tool"],
            &rev_req[0]["action_template"]["arguments"]["phase"],
        ),
        (
            &json!("task_context"),
            true,
            true,
            true,
            &json!("work_claim"),
            &json!("review"),
        )
    );
}

#[test]
fn full_grant_worker_preserves_implied_reviewer_phase_permissions() {
    let full_worker: CallerCapabilities = scoped_caps("write", &["worker"], &["full"]);
    let mut eligible = vec![sample_eligible_review()];
    enrich_section("eligible_reviews", &mut eligible, &full_worker);
    let mut sugg = vec![sample_suggestion()];
    enrich_section("eligible_suggestions", &mut sugg, &full_worker);
    let mut active_rev = vec![json!({
        "claim_state": "active_review", "project_id": "p1", "task_id": "t-rev",
        "task_revision": 2, "attempt_id": "att-r", "phase": "review",
        "review_request_id": "req-1", "target_manifest_id": "man-1", "gate": "review"
    })];
    enrich_section("active_reviews", &mut active_rev, &full_worker);
    assert_eq!(
        (
            &eligible[0]["next_action"]["tool"],
            &eligible[0]["action_template"]["arguments"]["phase"],
            &sugg[0]["next_action"]["tool"],
            &active_rev[0]["action_template"]["tool"],
        ),
        (
            &json!("work_claim"),
            &json!("review"),
            &json!("work_claim"),
            &json!("review_record"),
        )
    );
}
