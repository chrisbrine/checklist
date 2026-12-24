//! Pass 39 (CL-726) change-impact preview integration suite over PostgreSQL 19.
#![cfg(feature = "assembled-3i")]

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass32/server.rs"]
mod server;

#[path = "pass39_cl726/env.rs"]
mod env;
#[path = "pass39_cl726/scenarios.rs"]
mod scenarios;
#[path = "pass39_cl726/security.rs"]
mod security;
#[path = "pass39_cl726/seed.rs"]
mod seed;

#[tokio::test]
async fn cl_726_impact_preview_six_scenarios_confidence_and_checks() {
    let (env, mut mcp_a, _) = env::Cl726Env::start().await;
    scenarios::run(&env, &mut mcp_a).await;
}

#[tokio::test]
async fn cl_726_read_only_stale_recheck_grants_and_redaction() {
    let (env, mut mcp_a, mut mcp_b) = env::Cl726Env::start().await;
    security::run(&env, &mut mcp_a, &mut mcp_b).await;
}
