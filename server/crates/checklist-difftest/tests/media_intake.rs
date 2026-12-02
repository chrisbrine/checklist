//! 3Gb component gate with signed owner admission, brokered workers and isolated PostgreSQL.
#[path = "media_intake/commands.rs"]
mod commands;
#[path = "media_intake/harness.rs"]
mod harness;
#[expect(
    dead_code,
    reason = "this gate uses only part of the approved shared identity fixture"
)]
#[path = "identity/fixtures.rs"]
mod identity_fixture;
#[path = "media_intake/object_gate.rs"]
mod object_gate;
#[path = "media_intake/scenarios.rs"]
mod scenarios;

const FIXTURE: &str = include_str!("../fixtures/3Gb/intake.json");

#[tokio::test]
async fn frozen_intake_and_exact_publication() {
    assert!(
        std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some(),
        "use the disposable service gate"
    );
    scenarios::frozen().await;
}

#[tokio::test]
async fn page_and_capture_limits() {
    assert!(
        std::env::var_os("CHECKLIST_TEST_DATABASE_URL").is_some(),
        "use the disposable service gate"
    );
    scenarios::limits().await;
}

#[tokio::test]
async fn large_round_publishes_in_one_owner_operation() {
    scenarios::large_round(2049, false).await;
}

#[tokio::test]
async fn staged_large_subset_publishes_with_paged_manifest_membership() {
    scenarios::large_round(4097, true).await;
}

#[tokio::test]
async fn intake_get_etag_is_a_write_precondition() {
    scenarios::intake_etag().await;
}

#[tokio::test]
async fn publication_and_worker_plan_revision_keep_the_winning_records() {
    scenarios::publication_and_revision().await;
}

#[test]
fn selected_file_fence_and_exact_objects() {
    object_gate::run();
}
