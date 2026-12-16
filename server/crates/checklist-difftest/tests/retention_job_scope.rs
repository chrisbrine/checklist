//! Storage-job and receipt match plans on PostgreSQL. CL-696: the indexed storage-job
//! match equals the full walk and worker reads use their indexes. CL-698: items of
//! excluded jobs stay out of the token probe, every writer stores which items the match
//! reads, and the probe estimates do not grow with the target count. CL-682: the purge's
//! receipt reread uses its writer indexes. Kept apart from the `retention_records` target
//! so each test target stays within its 5,000-line limit.
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "retention_records/job_match.rs"]
mod job_match;
#[path = "retention_records/job_scope.rs"]
mod job_scope;
#[path = "retention_records/job_sql.rs"]
mod job_sql;

#[tokio::test]
async fn excluded_job_items_stay_out_of_the_token_probe() {
    job_scope::excluded_job_items_stay_out_of_the_token_probe().await;
}

#[tokio::test]
async fn every_writer_stores_whether_the_match_reads_an_item() {
    job_scope::every_writer_stores_whether_the_match_reads_an_item().await;
}

#[tokio::test]
async fn token_probe_estimates_ignore_the_target_count() {
    job_scope::token_probe_estimates_ignore_the_target_count().await;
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
async fn receipt_reread_uses_the_writer_indexes() {
    job_match::receipt_reread_uses_the_writer_indexes().await;
}
