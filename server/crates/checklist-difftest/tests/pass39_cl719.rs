//! Pass 39 (CL-719): Lightweight, project-specific agent startup:
//! - Acceptance [0]: binding-only `project_resolve` without duplicated candidates or project bodies
//! - Acceptance [1]: sealed `context_versions` reuse across `project_resolve`, `task_context`, and `work_resume`
//! - Acceptance [2]: unarchived-by-default `triage_list`, assigned-work `my_work` avoiding unrelated suggestions,
//!   opt-in queue/cross-project/historical lookup, and cold vs warm startup byte/call/offload metrics.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass39_cl719/server.rs"]
mod server;

#[path = "pass39_cl719/context_reuse.rs"]
mod context_reuse;
#[path = "pass39_cl719/discovery_and_metrics.rs"]
mod discovery_and_metrics;
#[path = "pass39_cl719/env.rs"]
mod env;
#[path = "pass39_cl719/offline_metrics.rs"]
mod offline_metrics;
#[path = "pass39_cl719/resolution.rs"]
mod resolution;

#[tokio::test]
async fn cl_719_offline_startup_metrics_and_offload_comparison() {
    offline_metrics::run().await;
}

#[tokio::test]
async fn cl_719_binding_only_resolution_exact_fallback_ambiguous_and_revoked() {
    resolution::run().await;
}

#[tokio::test]
async fn cl_719_context_versions_reuse_across_resolve_task_context_and_work_resume() {
    context_reuse::run().await;
}

#[tokio::test]
async fn cl_719_targeted_discovery_unarchived_triages_and_startup_measurements() {
    discovery_and_metrics::run().await;
}
