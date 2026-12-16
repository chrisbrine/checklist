//! Package 3Ha. Drive signed commands against a disposable PostgreSQL store.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

#[path = "retention_records/fence_measure.rs"]
mod fence_measure;
#[path = "retention_records/fence_scan.rs"]
mod fence_scan;
#[path = "retention_records/job_match.rs"]
mod job_match;
#[path = "retention_records/job_sql.rs"]
mod job_sql;
#[path = "retention_records/lock_starvation.rs"]
mod lock_starvation;
#[path = "retention_records/scenarios.rs"]
mod scenarios;

#[tokio::test]
async fn retention_component_and_swift_cases() {
    let expected: serde_json::Value =
        serde_json::from_str(include_str!("../fixtures/3Ha/scenarios.json")).unwrap();
    let actual = scenarios::run().await;
    assert_eq!(actual, expected);
    println!("3Ha {actual}");
}

#[tokio::test]
async fn no_op_and_all_shared_sweeps_never_block_on_corpus_fence() {
    lock_starvation::no_op_and_all_shared_sweeps_never_block_on_corpus_fence().await;
}

#[tokio::test]
async fn retention_scan_with_large_storage_jobs_keeps_concurrent_writes_live() {
    lock_starvation::retention_scan_with_large_storage_jobs_keeps_concurrent_writes_live().await;
}

#[tokio::test]
async fn storage_job_match_runs_under_the_corpus_fence() {
    fence_scan::storage_job_match_runs_under_the_corpus_fence().await;
}

#[tokio::test]
async fn closed_turn_keeps_an_object_named_by_a_job_written_before_the_fence() {
    fence_scan::closed_turn_keeps_an_object_named_by_a_job_written_before_the_fence().await;
}

#[tokio::test]
async fn job_match_covers_every_storage_job_column() {
    fence_scan::job_match_covers_every_storage_job_column().await;
}

#[tokio::test]
async fn indexed_job_match_equals_the_full_walk() {
    job_match::indexed_job_match_equals_the_full_walk().await;
}

#[tokio::test]
async fn worker_reads_use_their_indexes() {
    job_match::worker_reads_use_their_indexes().await;
}

#[tokio::test]
#[ignore = "opt-in production-scale measurement; run with --ignored --nocapture"]
async fn fence_hold_and_write_wait_at_production_scale() {
    fence_measure::fence_hold_and_write_wait_at_production_scale().await;
}
