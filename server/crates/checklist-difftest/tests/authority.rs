//! PostgreSQL component gate for the authority fragment.
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "authority/mcp_auth_collapse.rs"]
mod mcp_auth_collapse;
pub use checklist_difftest_support::browser::reader as reader;
#[path = "authority/scenarios.rs"]
mod scenarios;

pub use identity_fixture as fixtures;

const EXPECTED: &str = include_str!("../fixtures/3C/scenarios.json");

fn check(name: &str, actual: serde_json::Value) {
    let expected: serde_json::Value = serde_json::from_str(EXPECTED).unwrap();
    assert_eq!(actual, expected[name], "{name}");
    println!("3C {name} {actual}");
}

#[checklist_test_pg::pg_test]
async fn claim_and_owner_assignment() {
    check("claim", scenarios::claim_and_owner().await);
}

#[checklist_test_pg::pg_test]
async fn reservation_correctness_and_lock_time() {
    check("reservation", scenarios::reservation().await);
}

#[checklist_test_pg::pg_test]
async fn signed_scope_claim_and_adjustment() {
    scenarios::signed_scope_claim_and_adjustment().await;
}

#[checklist_test_pg::pg_test]
async fn signed_scope_batch() {
    scenarios::signed_scope_batch().await;
}

#[checklist_test_pg::pg_test]
async fn signed_scope_mcp_replay() {
    scenarios::signed_scope_mcp_replay().await;
}

#[checklist_test_pg::pg_test]
async fn signed_scope_mcp_request_budget() {
    scenarios::signed_scope_mcp_request_budget().await;
}

#[checklist_test_pg::pg_test]
async fn signed_scope_expires_during_ticket_lock() {
    scenarios::signed_scope_expires_during_ticket_lock().await;
}

#[checklist_test_pg::pg_test]
async fn delegation_and_sibling_capacity() {
    check("children", scenarios::children().await);
}

#[checklist_test_pg::pg_test]
async fn takeover_and_handoff() {
    check("transfer", scenarios::transfer().await);
}

#[checklist_test_pg::pg_test]
async fn takeover_and_handoff_notices_use_the_protected_writer() {
    scenarios::transfer_notices().await;
}

#[checklist_test_pg::pg_test]
async fn same_holder_recovery_deduplicates_and_informs_orchestrator() {
    scenarios::same_holder_recovery_deduplicates_and_informs_orchestrator().await;
}

#[checklist_test_pg::pg_test]
async fn takeover_displacing_orchestrator_or_child_uses_exact_role_notices() {
    scenarios::takeover_displacing_orchestrator_or_child_uses_exact_role_notices().await;
}

#[checklist_test_pg::pg_test]
async fn exact_generation_and_recovery() {
    check("recovery", scenarios::recovery().await);
}

#[checklist_test_pg::pg_test]
async fn recovery_without_action_or_reason_keeps_earlier_replies() {
    scenarios::recovery_without_action_or_reason().await;
}

#[checklist_test_pg::pg_test]
async fn restarted_holder_recovers_and_submits() {
    scenarios::restarted_holder_recovers_and_submits().await;
}

#[checklist_test_pg::pg_test]
async fn self_takeover_moves_to_holders_triage() {
    scenarios::self_takeover_moves_to_holders_triage().await;
}

#[checklist_test_pg::pg_test]
async fn pending_policy_survives_recovery() {
    scenarios::pending_policy_survives_recovery().await;
}

#[checklist_test_pg::pg_test]
async fn holder_note_reaches_live_triage_orchestrator() {
    scenarios::holder_note_reaches_live_triage_orchestrator().await;
}

#[checklist_test_pg::pg_test]
async fn verified_closure_returns_pickup() {
    check("closure", scenarios::closure().await);
}

#[checklist_test_pg::pg_test]
async fn review_target_and_prerequisites() {
    check("review", scenarios::target_and_prerequisites().await);
}

#[checklist_test_pg::pg_test]
async fn review_independence_by_native_conversation() {
    scenarios::independence().await;
}

#[checklist_test_pg::pg_test]
async fn frozen_batch_overlap() {
    scenarios::frozen().await;
}

#[checklist_test_pg::pg_test]
async fn exact_replay_and_fenced_history() {
    scenarios::replay_and_fenced().await;
}

#[checklist_test_pg::pg_test]
async fn remap_rechecks_before_claim_and_signed_owner_can_claim() {
    scenarios::remap_and_owner().await;
}

#[checklist_test_pg::pg_test]
async fn handoff_offer_from_child_notifies_the_root_orchestrator_once() {
    scenarios::child_offer_notifies_root_orchestrator().await;
}

#[checklist_test_pg::pg_test]
async fn ticket_rows_show_only_the_active_attempt_wait_and_progress() {
    scenarios::active_attempt_rows().await;
}
