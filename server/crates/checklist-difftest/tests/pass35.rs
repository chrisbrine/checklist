//! Pass 35 (CL-T147) retention, concurrency, bulk retirement, upload recovery,
//! broker resume, and bounded reconciliation integration suite over PostgreSQL 19.
pub use checklist_difftest_support::identity as identity_fixture;
pub(crate) use checklist_difftest_support::s3_stub as s3_stub;

#[path = "pass35/cl512_concurrency.rs"]
mod cl512_concurrency;
#[path = "pass35/cl561_retention.rs"]
mod cl561_retention;
#[path = "pass35/cl571_stalled_put.rs"]
mod cl571_stalled_put;
#[path = "pass35/cl573_broker_resume.rs"]
mod cl573_broker_resume;
#[path = "pass35/cl588_bulk_retirement.rs"]
mod cl588_bulk_retirement;
#[path = "pass35/cl661_reconcile.rs"]
mod cl661_reconcile;
#[path = "pass35/harness.rs"]
mod harness;

#[checklist_test_pg::pg_test]
async fn cl561_retention_writes_and_rollback() {
    let env = harness::Pass35Env::start().await;
    cl561_retention::run(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl512_reads_checkpoints_under_long_operation() {
    let env = harness::Pass35Env::start().await;
    cl512_concurrency::run(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl588_bulk_retirement_long_history_and_triage_trash() {
    let env = harness::Pass35Env::start().await;
    cl588_bulk_retirement::run(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl571_stalled_put_completion_recovery_and_refusals() {
    let env = harness::Pass35Env::start().await;
    cl571_stalled_put::run(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl573_interrupted_attachment_resume_across_broker_restart() {
    let env = harness::Pass35Env::start().await;
    cl573_broker_resume::run(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl661_bounded_write_reconciliation_and_lost_replies() {
    let env = harness::Pass35Env::start().await;
    cl661_reconcile::run(&env).await;
}
