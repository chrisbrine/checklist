//! CL-716 tests: bounded multi-project change-feed memory, oracle paging, and isolation.

#[path = "changes_bounded/harness.rs"]
mod harness;
#[path = "changes_bounded/harness_metrics.rs"]
mod harness_metrics;
#[path = "changes_bounded/isolation.rs"]
mod isolation;
#[path = "changes_bounded/isolation_seed.rs"]
mod isolation_seed;
#[path = "changes_bounded/oracle.rs"]
mod oracle;
#[path = "changes_bounded/orchestration.rs"]
mod orchestration;
#[path = "changes_bounded/scale.rs"]
mod scale;

#[checklist_test_pg::pg_test]
async fn cl716_scale_curve_1_to_64_projects() {
    scale::scale_curve_1_to_64_projects().await;
}

#[checklist_test_pg::pg_test]
async fn cl716_scale_64_projects_full_scope() {
    scale::scale_64_projects_full_scope().await;
}

#[checklist_test_pg::pg_test]
async fn cl716_scale_64_projects_reverse_order() {
    scale::scale_64_projects_reverse_order().await;
}

#[checklist_test_pg::pg_test]
async fn cl716_scale_single_busy_project_in_64_scope() {
    scale::scale_single_busy_project_in_64_scope().await;
}

#[checklist_test_pg::pg_test]
async fn cl716_scale_sparse_64_projects() {
    scale::scale_sparse_64_projects().await;
}

#[checklist_test_pg::pg_test]
async fn cl716_oracle_paged_feed_with_noise_and_grouped_edits() {
    oracle::oracle_paged_feed_with_noise_and_grouped_edits().await;
}

#[checklist_test_pg::pg_test]
async fn cl716_oracle_paged_feed_under_concurrent_writes() {
    oracle::oracle_paged_feed_under_concurrent_writes().await;
}

#[checklist_test_pg::pg_test]
async fn cl716_isolation_repeated_ids_visibility_grants_and_zero_ack() {
    isolation::isolation_repeated_ids_visibility_grants_and_zero_ack().await;
}

#[checklist_test_pg::pg_test]
async fn cl716_my_work_live_orchestration_group_subjects() {
    orchestration::my_work_live_orchestration_group_subjects().await;
}
