//! Package 3B's PostgreSQL service gates.
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "triages/scenarios.rs"]
mod scenarios;

const EXPECTED: &str = include_str!("../fixtures/3B/scenarios.json");

#[checklist_test_pg::pg_test]
async fn membership_and_work() {
    run("membership", scenarios::membership().await);
}

#[checklist_test_pg::pg_test]
async fn orchestration_and_rebind() {
    run("orchestration", scenarios::orchestration().await);
}

#[checklist_test_pg::pg_test]
async fn native_orchestration_fences_scope_policy_and_execution_domain() {
    scenarios::native_scope().await;
}

#[checklist_test_pg::pg_test]
async fn atomic_done_rechecks_direction_readiness_for_every_member() {
    scenarios::atomic_direction().await;
}

#[checklist_test_pg::pg_test]
async fn atomic_transition_and_discovery_race() {
    run("transition", scenarios::transition().await);
}

#[checklist_test_pg::pg_test]
async fn projection_and_membership_batch() {
    scenarios::projection_and_membership_batch().await;
}

#[checklist_test_pg::pg_test]
async fn wrong_completion_cursor_keys_leave_a_failure_receipt() {
    scenarios::wrong_completion_cursor_keys().await;
}

#[checklist_test_pg::pg_test]
async fn membership_replacement_archives_only_empty_final_plans() {
    scenarios::membership_replacement().await;
}

#[checklist_test_pg::pg_test]
async fn issuer_revocation_archives_a_now_empty_triage() {
    scenarios::issuer_revocation().await;
}

#[checklist_test_pg::pg_test]
async fn last_member_exit_serializes_with_issuer_revocation() {
    scenarios::last_member_exit_and_revocation().await;
}

#[checklist_test_pg::pg_test]
async fn reenrollment_keeps_only_the_proven_binding() {
    scenarios::reenrollment_authority().await;
}

#[checklist_test_pg::pg_test]
async fn plan_restart_links_the_finished_orchestration() {
    scenarios::plan_restart().await;
}

#[checklist_test_pg::pg_test]
async fn exit_timestamp_is_written_once() {
    scenarios::exit_timestamp().await;
}

fn run(case: &str, observations: serde_json::Value) {
    let expected: serde_json::Value = serde_json::from_str(EXPECTED).unwrap();
    assert_eq!(observations, expected[case], "{case}");
    println!("3B {case} trace {observations}");
}

#[path = "compact_lists/mod.rs"]
mod suite_compact_lists;
#[path = "ticket_search/mod.rs"]
mod suite_ticket_search;
