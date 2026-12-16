//! Opt-in retention measurements at production and live size. Each one
//! seeds its own disposable store; run them with `--ignored --nocapture`.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

#[path = "retention_records/fence_measure.rs"]
mod fence_measure;
#[path = "retention_records/job_sql.rs"]
mod job_sql;
#[path = "retention_records/purge_fixture.rs"]
mod purge_fixture;
#[path = "retention_records/purge_measure.rs"]
mod purge_measure;
#[path = "retention_records/support.rs"]
mod support;

#[tokio::test]
#[ignore = "opt-in production-scale measurement; run with --ignored --nocapture"]
async fn fence_hold_and_write_wait_at_production_scale() {
    fence_measure::fence_hold_and_write_wait_at_production_scale().await;
}

#[tokio::test]
#[ignore = "opt-in live-size measurement; run with --ignored purge_fence --nocapture"]
async fn purge_fence_hold_at_live_size() {
    purge_measure::purge_fence_hold_at_live_size().await;
}
