//! PostgreSQL package 3D gate and normalized Swift reference comparisons.

#[path = "review/batches.rs"]
mod batches;
#[path = "review/council.rs"]
mod council;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "review/review_cursor.rs"]
mod review_cursor;
#[path = "review/runner_publication.rs"]
mod runner_publication;
#[path = "review/scenarios.rs"]
mod scenarios;
#[path = "review/setup.rs"]
mod setup;
#[path = "review/wire_receipts.rs"]
mod wire_receipts;

const EXPECTED: &str = include_str!("../fixtures/3D/scenarios.json");

fn check(name: &str, actual: serde_json::Value) {
    let expected: serde_json::Value = serde_json::from_str(EXPECTED).unwrap();
    assert_eq!(actual, expected[name], "{name}");
    println!("3D {name} {actual}");
}

#[checklist_test_pg::pg_test]
async fn exact_submission() {
    check("submission", scenarios::submission().await);
}

#[checklist_test_pg::pg_test]
async fn all_recorded_contributors_are_excluded() {
    check("independence", scenarios::independence().await);
}

#[checklist_test_pg::pg_test]
async fn verdict_outcomes_and_replay() {
    check("verdicts", scenarios::verdicts().await);
}

#[checklist_test_pg::pg_test]
async fn verdicts_route_only_to_the_recorded_return_triage() {
    check("return_triage", scenarios::return_triage().await);
}

#[checklist_test_pg::pg_test]
async fn ungrouped_submission_leaves_the_reviewer_triage() {
    scenarios::ungrouped_return().await;
}

#[checklist_test_pg::pg_test]
async fn batch_reject_notifies_the_return_orchestrator_once() {
    batches::reject_notice().await;
}

#[checklist_test_pg::pg_test]
async fn last_required_gate_completes() {
    check("gates", scenarios::gates().await);
}

#[checklist_test_pg::pg_test]
async fn fresh_review_and_explicit_finding_resolution() {
    check("reentry", scenarios::reentry().await);
}

#[checklist_test_pg::pg_test]
async fn frozen_batch_and_independent_siblings() {
    check("batches", batches::scenario().await);
}

#[checklist_test_pg::pg_test]
async fn prepared_disposition_and_policy_retry() {
    batches::disposition_and_policy_retry().await;
}

#[checklist_test_pg::pg_test]
async fn stale_allocation_is_atomic() {
    batches::stale_allocation_is_atomic().await;
}

#[checklist_test_pg::pg_test]
async fn batch_claim_replay_rotates_only_live_tokens() {
    batches::dispatch_replay_rotates_live_tokens().await;
}

#[checklist_test_pg::pg_test]
async fn paused_stale_review_is_atomic() {
    batches::paused_stale_review_rolls_back_all_members().await;
}

#[checklist_test_pg::pg_test]
async fn direction_cursor_is_bound_to_context_and_caller() {
    scenarios::exact_direction_cursor().await;
}

#[checklist_test_pg::pg_test]
async fn immutable_acceptance_evidence_and_carried_results() {
    scenarios::exact_acceptance_map().await;
}

#[checklist_test_pg::pg_test]
async fn retained_runner_report_matches_its_managed_publication() {
    runner_publication::retained_runner_report().await;
}

#[checklist_test_pg::pg_test]
async fn retained_reviewer_report_keeps_exact_publication_eligibility() {
    runner_publication::retained_reviewer_report().await;
}

#[checklist_test_pg::pg_test]
async fn runner_report_refuses_unproved_publications() {
    runner_publication::rejects_unproved_publications().await;
}

#[checklist_test_pg::pg_test]
async fn blocked_return_keeps_the_current_physical_reservation() {
    scenarios::return_never_reacquires_a_conflicting_file().await;
}

#[checklist_test_pg::pg_test]
async fn bounded_batch_review_retry_reuses_original_operation() {
    batches::bounded_retry_keeps_original_operation().await;
}

#[checklist_test_pg::pg_test]
async fn reviewer_report_is_bound_to_a_finalized_managed_upload() {
    scenarios::reviewer_report_uses_exact_finalized_upload().await;
}

#[checklist_test_pg::pg_test]
async fn release_set_checks_the_observed_member_revision_map() {
    scenarios::release_set_requires_exact_observed_members().await;
}

#[checklist_test_pg::pg_test]
async fn future_rubric_changes_preserve_the_active_review_requirement() {
    scenarios::review_rubric_stays_pinned_until_next_claim().await;
}

#[checklist_test_pg::pg_test]
async fn required_source_evidence_matches_the_verified_capture() {
    scenarios::source_reference_names_the_exact_verified_capture().await;
}

#[checklist_test_pg::pg_test]
async fn playtest_schema_retains_only_cited_bundle_files() {
    scenarios::playtest_cited_files().await;
}

#[checklist_test_pg::pg_test]
async fn playtest_draft_saved_before_upgrade_still_publishes() {
    scenarios::immutable_evidence::legacy_playtest_draft().await;
}

#[checklist_test_pg::pg_test]
async fn assessment_schema_accepts_blocked_rows_and_exact_decision_digests() {
    scenarios::assessment_references_and_reason().await;
}

#[checklist_test_pg::pg_test]
async fn finding_evidence_refs_accept_exactly_the_published_forms() {
    scenarios::immutable_evidence::finding_refs::finding_refs_match_the_published_forms().await;
}

#[checklist_test_pg::pg_test]
async fn review_draft_schema_accepts_and_publishes_a_pass_reason() {
    scenarios::review_draft_with_reason().await;
}

#[checklist_test_pg::pg_test]
async fn review_context_refreshes_direction_cursor_without_task_context() {
    review_cursor::review_context_refreshes_direction_cursor_without_task_context().await;
}

#[checklist_test_pg::pg_test]
async fn review_work_claim_refreshes_verified_direction_cursor() {
    review_cursor::review_work_claim_refreshes_verified_direction_cursor().await;
}

#[path = "review/review_prepare_parity.rs"]
mod suite_review_prepare_parity;
