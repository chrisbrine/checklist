//! Pass 39 (CL-726) change-impact preview integration suite over PostgreSQL 19.
pub(crate) use checklist_difftest_support::identity as identity_fixture;
mod server {
    pub(crate) use checklist_difftest_support::https::start_minimal_https as start;
}

#[path = "env.rs"]
mod env;
#[path = "scenarios.rs"]
mod scenarios;
#[path = "security.rs"]
mod security;
#[path = "seed.rs"]
mod seed;

#[checklist_test_pg::pg_test]
async fn cl_726_impact_preview_six_scenarios_confidence_and_checks() {
    let (env, mut mcp_a, _) = env::Cl726Env::start().await;
    scenarios::run(&env, &mut mcp_a).await;
}

#[checklist_test_pg::pg_test]
async fn cl_726_read_only_stale_recheck_grants_and_redaction() {
    let (env, mut mcp_a, mut mcp_b) = env::Cl726Env::start().await;
    security::run(&env, &mut mcp_a, &mut mcp_b).await;
}
