//! Package 3Ha. Drive signed commands against a disposable PostgreSQL store.

pub use checklist_difftest_support::identity as identity_fixture;

#[path = "retention_records/fence_scan.rs"]
mod fence_scan;
#[path = "retention_records/lock_starvation.rs"]
mod lock_starvation;
#[path = "retention_records/purge_fixture.rs"]
mod purge_fixture;
#[path = "retention_records/purge_scan.rs"]
mod purge_scan;
#[path = "retention_records/scenarios.rs"]
mod scenarios;
#[path = "retention_records/support.rs"]
mod support;
#[path = "retention_records/table_gate.rs"]
mod table_gate;

#[checklist_test_pg::pg_test]
async fn retention_component_and_swift_cases() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/3Ha/scenarios.json")).unwrap();
    let actual = scenarios::run().await;
    assert_eq!(actual, expected);
    println!("3Ha {actual}");
}

#[checklist_test_pg::pg_test]
async fn no_op_and_all_shared_sweeps_never_block_on_corpus_fence() {
    lock_starvation::no_op_and_all_shared_sweeps_never_block_on_corpus_fence().await;
}

#[checklist_test_pg::pg_test]
async fn retention_scan_with_large_storage_jobs_keeps_concurrent_writes_live() {
    lock_starvation::retention_scan_with_large_storage_jobs_keeps_concurrent_writes_live().await;
}

#[checklist_test_pg::pg_test]
async fn storage_job_match_runs_under_the_corpus_fence() {
    fence_scan::storage_job_match_runs_under_the_corpus_fence().await;
}

#[checklist_test_pg::pg_test]
async fn closed_turn_keeps_an_object_named_by_a_job_written_before_the_fence() {
    fence_scan::closed_turn_keeps_an_object_named_by_a_job_written_before_the_fence().await;
}

#[checklist_test_pg::pg_test]
async fn job_match_covers_every_storage_job_column() {
    fence_scan::job_match_covers_every_storage_job_column().await;
}

#[checklist_test_pg::pg_test]
async fn receipt_match_runs_outside_the_corpus_fence() {
    purge_scan::receipt_match_runs_outside_the_corpus_fence().await;
}

#[checklist_test_pg::pg_test]
async fn purge_reads_only_events_that_name_the_ticket() {
    purge_scan::purge_reads_only_events_that_name_the_ticket().await;
}

#[checklist_test_pg::pg_test]
async fn purge_covers_receipts_and_events_written_after_the_match() {
    purge_scan::purge_covers_receipts_and_events_written_after_the_match().await;
}

#[checklist_test_pg::pg_test]
async fn indexed_history_matches_the_full_project_match() {
    purge_scan::indexed_history_matches_the_full_project_match().await;
}
