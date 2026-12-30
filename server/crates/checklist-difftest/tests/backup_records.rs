//! 3Hb drives real signed admission, receipts and retention in disposable PostgreSQL.

pub use checklist_difftest_support::identity as identity_fixture;

#[path = "backup_records/application_restore.rs"]
mod application_restore;
#[path = "backup_records/browser_restore.rs"]
mod browser_restore;
#[path = "backup_records/retired_locators.rs"]
mod retired_locators;
#[path = "backup_records/scenarios.rs"]
mod scenarios;

#[checklist_test_pg::pg_test]
async fn owner_commands_refuse_invalid_proof_before_admission() {
    scenarios::owner_commands_refuse_invalid_proof_before_admission().await;
}

#[checklist_test_pg::pg_test]
async fn backup_component_and_swift_cases() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/3Hb/scenarios.json")).unwrap();
    let actual = scenarios::run().await;
    for field in ["committed", "first_error", "retention", "restore"] {
        assert_eq!(actual[field], expected[field], "{field}");
    }
    // Swift still accepts a local owner answer and uses a daily rule.
    assert_eq!(
        actual["consent"]["foreign_answer"],
        expected["consent"]["foreign_answer"]
    );
    println!("3Hb {actual}");
}

#[checklist_test_pg::pg_test]
async fn accepted_restore_protects_source_before_claim() {
    scenarios::accepted_restore_protects_source_before_claim().await;
}

#[checklist_test_pg::pg_test]
async fn interrupted_restore_replay_is_receipt_only() {
    scenarios::interrupted_restore_replay_is_receipt_only().await;
}

#[checklist_test_pg::pg_test]
async fn retention_crosses_inventory_pages() {
    scenarios::retention_crosses_inventory_pages().await;
}

#[checklist_test_pg::pg_test]
async fn retention_counts_only_verified_usable_generations() {
    scenarios::retention_counts_only_verified_usable_generations().await;
}

#[checklist_test_pg::pg_test]
async fn retention_uses_signed_installation_count() {
    scenarios::retention_uses_signed_installation_count().await;
}

#[checklist_test_pg::pg_test]
async fn retention_protects_the_pre_upgrade_backup() {
    scenarios::retention_protects_the_pre_upgrade_backup().await;
}

#[checklist_test_pg::pg_test]
async fn backup_publication_and_prune_share_the_fence() {
    scenarios::backup_publication_and_prune_share_the_fence().await;
}

#[checklist_test_pg::pg_test]
async fn large_restore_preview_preserves_the_owner_projection() {
    scenarios::large_restore_preview_preserves_the_owner_projection().await;
}

#[checklist_test_pg::pg_test]
async fn operator_protect_upgrade_marks_verified_backup_and_refuses_invalid() {
    scenarios::operator_protect_upgrade_marks_verified_backup_and_refuses_invalid().await;
}

#[checklist_test_pg::pg_test]
async fn operator_protect_upgrade_serializes_with_publication_under_api_role() {
    scenarios::operator_protect_upgrade_serializes_with_publication_under_api_role().await;
}

#[checklist_test_pg::pg_test]
async fn verified_application_restore_stays_fenced_and_revokes_old_authority() {
    application_restore::verified_application_restore_stays_fenced_and_revokes_old_authority()
        .await;
}

#[checklist_test_pg::pg_test]
async fn retired_locators_skips_drained_generations_and_keeps_live() {
    retired_locators::retired_locators_skips_drained_generations_and_keeps_live().await;
}

#[checklist_test_pg::pg_test]
async fn browser_reader_restore_proof_verifies_and_non_owners_refused() {
    browser_restore::browser_reader_restore_proof_verifies_and_non_owners_refused().await;
}
