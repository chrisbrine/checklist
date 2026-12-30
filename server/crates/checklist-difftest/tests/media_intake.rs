//! 3Gb component gate with signed owner admission, brokered workers and isolated PostgreSQL.
#[path = "media_intake/commands.rs"]
mod commands;
#[path = "media_intake/harness.rs"]
mod harness;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "media_intake/scenarios.rs"]
mod scenarios;
#[path = "media_intake/selected.rs"]
mod selected;

const FIXTURE: &str = include_str!("../fixtures/3Gb/intake.json");

#[checklist_test_pg::pg_test]
async fn frozen_intake_and_exact_publication() {
    scenarios::frozen().await;
}

#[checklist_test_pg::pg_test]
async fn mixed_draft_terminal_selection_publishes_only_ready_items() {
    scenarios::mixed_draft().await;
}

#[checklist_test_pg::pg_test]
async fn page_and_capture_limits() {
    scenarios::limits().await;
}

#[checklist_test_pg::pg_test]
async fn large_round_publishes_in_one_owner_operation() {
    scenarios::large_round(2049, false).await;
}

#[checklist_test_pg::pg_test]
async fn staged_large_subset_publishes_with_paged_manifest_membership() {
    scenarios::large_round(4097, true).await;
}

#[checklist_test_pg::pg_test]
async fn intake_get_etag_is_a_write_precondition() {
    scenarios::intake_etag().await;
}

#[checklist_test_pg::pg_test]
async fn publication_and_worker_plan_revision_keep_the_winning_records() {
    scenarios::publication_and_revision().await;
}
