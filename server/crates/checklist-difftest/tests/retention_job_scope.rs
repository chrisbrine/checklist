//! Storage-job and receipt match plans on PostgreSQL. CL-696: the indexed storage-job
//! match equals the full walk and worker reads use their indexes. CL-698: items of
//! excluded jobs stay out of the token probe, every writer stores which items the match
//! reads, and the probe estimates do not grow with the target count. CL-682: the purge's
//! receipt reread uses its writer indexes. CL-706: migration 070233 retires the unproven
//! rows move import wrote for oversized storage jobs, and closed turns then prove like a
//! store that never had them. Kept apart from the `retention_records` target so each
//! test target stays within its 5,000-line limit.
#[path = "retention_records/b1_b5_plans.rs"]
mod b1_b5_plans;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "retention_records/imported_markers.rs"]
mod imported_markers;
#[path = "retention_records/job_match.rs"]
mod job_match;
#[path = "retention_records/job_scope.rs"]
mod job_scope;
#[path = "retention_records/job_sql.rs"]
mod job_sql;
#[path = "retention_records/marker_fixture.rs"]
mod marker_fixture;
#[path = "retention_records/mock_s3.rs"]
mod mock_s3;
#[path = "retention_records/recheck_fence.rs"]
mod recheck_fence;
#[path = "retention_records/recheck_fixture.rs"]
mod recheck_fixture;
#[path = "retention_records/record_proofs.rs"]
mod record_proofs;
#[path = "retention_records/record_proofs_fixture.rs"]
mod record_proofs_fixture;
#[path = "retention_records/record_proofs_measure.rs"]
mod record_proofs_measure;
#[path = "retention_records/record_proofs_races.rs"]
mod record_proofs_races;
#[path = "retention_records/s3_loopback.rs"]
mod s3_loopback;
#[path = "retention_records/table_gate.rs"]
mod table_gate;

#[checklist_test_pg::pg_test]
async fn excluded_job_items_stay_out_of_the_token_probe() {
    job_scope::excluded_job_items_stay_out_of_the_token_probe().await;
}

#[checklist_test_pg::pg_test]
async fn every_writer_stores_whether_the_match_reads_an_item() {
    job_scope::every_writer_stores_whether_the_match_reads_an_item().await;
}

#[checklist_test_pg::pg_test]
async fn token_probe_estimates_ignore_the_target_count() {
    job_scope::token_probe_estimates_ignore_the_target_count().await;
}

#[checklist_test_pg::pg_test]
async fn indexed_job_match_equals_the_full_walk() {
    job_match::indexed_job_match_equals_the_full_walk().await;
}

#[checklist_test_pg::pg_test]
async fn worker_reads_use_their_indexes() {
    job_match::worker_reads_use_their_indexes().await;
}

#[checklist_test_pg::pg_test]
async fn receipt_reread_uses_the_writer_indexes() {
    job_match::receipt_reread_uses_the_writer_indexes().await;
}

#[checklist_test_pg::pg_test]
async fn imported_job_markers_keep_every_closed_ticket_until_the_repair() {
    imported_markers::imported_job_markers_keep_every_closed_ticket_until_the_repair().await;
}

#[checklist_test_pg::pg_test]
async fn repair_retires_only_storage_job_markers_that_name_no_epic() {
    marker_fixture::repair_retires_only_storage_job_markers_that_name_no_epic().await;
}

#[checklist_test_pg::pg_test]
async fn b1_ownership_and_objects_use_070229_indexes() {
    b1_b5_plans::b1_ownership_and_objects_use_070229_indexes().await;
}

#[checklist_test_pg::pg_test]
async fn b5_backup_missing_media_export_use_indexes() {
    b1_b5_plans::b5_backup_missing_media_export_use_indexes().await;
}

#[checklist_test_pg::pg_test]
async fn b1_owned_rows_reaches_multihop_workflow_and_both_relation_sides() {
    b1_b5_plans::b1_owned_rows_reaches_multihop_workflow_and_both_relation_sides().await;
}

#[checklist_test_pg::pg_test]
async fn cleanup_worker_recheck_runs_preview_refs_outside_corpus_fence() {
    recheck_fence::cleanup_worker_recheck_runs_preview_refs_outside_corpus_fence().await;
}

#[checklist_test_pg::pg_test]
async fn preview_refs_scans_run_outside_corpus_fence_for_sweeps() {
    recheck_fence::preview_refs_scans_run_outside_corpus_fence_for_sweeps().await;
}

#[checklist_test_pg::pg_test]
async fn concurrent_preview_and_large_record_writes_after_prescan_are_caught() {
    recheck_fence::concurrent_preview_and_large_record_writes_after_prescan_are_caught().await;
}

#[checklist_test_pg::pg_test]
async fn purge_limit_overflow_does_not_rescan_commands_under_corpus_fence() {
    recheck_fence::purge_limit_overflow_does_not_rescan_commands_under_corpus_fence().await;
}
