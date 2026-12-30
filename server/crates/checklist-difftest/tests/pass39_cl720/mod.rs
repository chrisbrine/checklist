//! CL-720 PostgreSQL 19 tests: change-feed anchors, snapshot continuations, and HTTP/MCP wiring.

pub(crate) use checklist_difftest_support::identity as identity_fixture;
mod server {
    pub(crate) use checklist_difftest_support::https::start_minimal_https as start;
}

#[path = "anchors.rs"]
mod anchors;
#[path = "checkpoints.rs"]
mod checkpoints;
#[path = "continuations.rs"]
mod continuations;
#[path = "harness.rs"]
mod harness;
#[path = "isolation.rs"]
mod isolation;
#[path = "mcp_e2e.rs"]
mod mcp_e2e;
#[path = "runtime_wiring.rs"]
mod runtime_wiring;

#[checklist_test_pg::pg_test]
async fn cl720_december_ticket_excludes_october_project_history() {
    anchors::december_ticket_excludes_october_project_history().await;
}

#[checklist_test_pg::pg_test]
async fn cl720_checkpoints_interrupted_work_and_absent_checkpoints() {
    checkpoints::checkpoints_interrupted_work_and_absent_checkpoints().await;
}

#[checklist_test_pg::pg_test]
async fn cl720_snapshot_continuations_gap_free_pagination_and_mid_read_commits() {
    continuations::snapshot_continuations_gap_free_pagination_and_mid_read_commits().await;
}

#[checklist_test_pg::pg_test]
async fn cl720_missing_resume_expired_cursors_changed_grants_and_zero_side_effects() {
    isolation::missing_resume_expired_cursors_changed_grants_and_zero_side_effects().await;
}

#[checklist_test_pg::pg_test]
async fn cl720_runtime_reads_emit_redeemable_snapshot_continuations() {
    runtime_wiring::runtime_reads_emit_redeemable_snapshot_continuations().await;
}

#[checklist_test_pg::pg_test]
async fn cl720_mcp_and_http_anchored_changes_and_continuations() {
    mcp_e2e::mcp_and_http_anchored_changes_and_continuations().await;
}
