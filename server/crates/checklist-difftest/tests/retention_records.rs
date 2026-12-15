//! Package 3Ha. Drive signed commands against a disposable PostgreSQL store.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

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
