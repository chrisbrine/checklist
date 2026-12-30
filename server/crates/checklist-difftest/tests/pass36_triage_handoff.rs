//! Pass 36 (CL-665): Prove a multi-agent Triage survives a handoff and partial review
//! over a disposable PostgreSQL 19 store, real HTTPS MCP routes, and real ObjectStack uploads.

pub use checklist_difftest_support::identity as identity_fixture;
pub(crate) use checklist_difftest_support::https as pass36_https;
pub(crate) use checklist_difftest_support::s3_stub as s3_stub;

#[path = "pass36_triage_handoff/ac1_bulk.rs"]
mod ac1_bulk;
#[path = "pass36_triage_handoff/ac1_parallel.rs"]
mod ac1_parallel;
#[path = "pass36_triage_handoff/ac2_handoff.rs"]
mod ac2_handoff;
#[path = "pass36_triage_handoff/ac2_notices.rs"]
mod ac2_notices;
#[path = "pass36_triage_handoff/ac3_outcome.rs"]
mod ac3_outcome;
#[path = "pass36_triage_handoff/ac3_review.rs"]
mod ac3_review;
#[path = "pass36_triage_handoff/ac3_rework.rs"]
mod ac3_rework;
#[path = "pass36_triage_handoff/bootstrap.rs"]
mod bootstrap;
#[path = "pass36_triage_handoff/cl736_client.rs"]
mod cl736_client;
#[path = "pass36_triage_handoff/cl736_cross_workspace.rs"]
mod cl736_cross_workspace;
#[path = "pass36_triage_handoff/cl736_refusals.rs"]
mod cl736_refusals;
#[path = "pass36_triage_handoff/env.rs"]
mod env;
#[path = "pass36_triage_handoff/env_io.rs"]
mod env_io;

/// AC 1 (bulk): Prove `task_bulk_edit` preview, membership change, stale apply
/// (`BULK_CONFLICT` / `MEMBERSHIP_CONFLICT`, zero partial assignment), non-orchestrator
/// guard (`TRIAGE_ORCHESTRATED`), and guarded `task_bulk_undo` (`REVISION_CONFLICT`,
/// clean restore, and `UNDO_CONFLICT` with zero partial undo).
#[checklist_test_pg::pg_test]
async fn cl665_ac1_bulk_edit_stale_apply_and_guarded_undo() {
    let Some(env) = env::Env::try_start().await else {
        return;
    };
    ac1_bulk::run(&env).await;
}

/// AC 1 + AC 2 + AC 3 end-to-end on one isolated multi-agent Triage with seven separate
/// enrolled sessions (Coordinator A/B, Workers A/B/B2/C, Independent Reviewer R).
#[checklist_test_pg::pg_test]
async fn cl665_multi_agent_triage_handoff_and_partial_review() {
    let Some(env) = env::Env::try_start().await else {
        return;
    };
    let claimed = ac1_parallel::run(&env).await;
    let handed = ac2_handoff::run(&env, claimed).await;
    let partial = ac3_review::run(&env, handed).await;
    let reviewed = ac3_rework::run(&env, partial).await;
    ac3_outcome::run(&env, reviewed).await;
}

/// CL-736: Cross-workspace `work_handoff_accept` and `work_child_accept` with active
/// `file_scopes` succeed with valid signed `FileScopeReport`s while missing, escaping,
/// invalid, or mismatched scopes refuse and inherited reservations stay enforced.
#[checklist_test_pg::pg_test]
async fn cl736_cross_workspace_handoff_and_child_accept_with_file_scopes() {
    let Some(env) = env::Env::try_start().await else {
        return;
    };
    cl736_cross_workspace::run(&env).await;
}
