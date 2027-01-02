//! Pass 39 (CL-719): Lightweight, project-specific agent startup:
//! - Acceptance [0]: binding-only `project_resolve` without duplicated candidates or project bodies
//! - Acceptance [1]: sealed `context_versions` reuse across `project_resolve`, `task_context`, and `work_resume`
//! - Acceptance [2]: unarchived-by-default `triage_list`, assigned-work `my_work` avoiding unrelated suggestions,
//!   opt-in queue/cross-project/historical lookup, and cold vs warm startup byte/call/offload metrics.

pub(crate) use checklist_difftest_support::identity as identity_fixture;
#[path = "server.rs"]
mod server;
mod cl1079;

#[path = "context_reuse.rs"]
mod context_reuse;
#[path = "discovery_and_metrics.rs"]
mod discovery_and_metrics;
#[path = "env.rs"]
mod env;
#[path = "offline_metrics.rs"]
mod offline_metrics;
#[path = "resolution.rs"]
mod resolution;

#[checklist_test_pg::pg_test]
async fn cl_719_offline_startup_metrics_and_offload_comparison() {
    offline_metrics::run().await;
}

#[checklist_test_pg::pg_test]
async fn cl_719_binding_only_resolution_exact_fallback_ambiguous_and_revoked() {
    resolution::run().await;
}

#[checklist_test_pg::pg_test]
async fn cl_719_context_versions_reuse_across_resolve_task_context_and_work_resume() {
    context_reuse::run().await;
}

#[checklist_test_pg::pg_test]
async fn cl_719_targeted_discovery_unarchived_triages_and_startup_measurements() {
    discovery_and_metrics::run().await;
}
