//! CL-720 PostgreSQL 19 tests: change-feed anchors, snapshot continuations, and HTTP/MCP wiring.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass32/server.rs"]
mod server;

#[path = "pass39_cl720/anchors.rs"]
mod anchors;
#[path = "pass39_cl720/checkpoints.rs"]
mod checkpoints;
#[path = "pass39_cl720/continuations.rs"]
mod continuations;
#[path = "pass39_cl720/harness.rs"]
mod harness;
#[path = "pass39_cl720/isolation.rs"]
mod isolation;
#[path = "pass39_cl720/mcp_e2e.rs"]
mod mcp_e2e;
#[path = "pass39_cl720/runtime_wiring.rs"]
mod runtime_wiring;

#[tokio::test]
async fn cl720_december_ticket_excludes_october_project_history() {
    anchors::december_ticket_excludes_october_project_history().await;
}

#[tokio::test]
async fn cl720_checkpoints_interrupted_work_and_absent_checkpoints() {
    checkpoints::checkpoints_interrupted_work_and_absent_checkpoints().await;
}

#[tokio::test]
async fn cl720_snapshot_continuations_gap_free_pagination_and_mid_read_commits() {
    continuations::snapshot_continuations_gap_free_pagination_and_mid_read_commits().await;
}

#[tokio::test]
async fn cl720_missing_resume_expired_cursors_changed_grants_and_zero_side_effects() {
    isolation::missing_resume_expired_cursors_changed_grants_and_zero_side_effects().await;
}

#[tokio::test]
async fn cl720_runtime_reads_emit_redeemable_snapshot_continuations() {
    runtime_wiring::runtime_reads_emit_redeemable_snapshot_continuations().await;
}

#[tokio::test]
async fn cl720_mcp_and_http_anchored_changes_and_continuations() {
    mcp_e2e::mcp_and_http_anchored_changes_and_continuations().await;
}
