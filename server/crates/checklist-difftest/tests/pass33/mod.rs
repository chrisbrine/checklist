//! Pass 33 (CL-T159) parallel coordination integration suite over PostgreSQL 19.

pub(crate) use checklist_difftest_support::identity as identity_fixture;
mod server {
    pub(crate) use checklist_difftest_support::https::start_minimal_https as start;
}

#[path = "harness.rs"]
mod harness;
#[path = "cl651_waits.rs"]
mod cl651_waits;
#[path = "cl652_notices.rs"]
mod cl652_notices;
#[path = "cl653_overview.rs"]
mod cl653_overview;
#[path = "cl654_reservations.rs"]
mod cl654_reservations;
#[path = "cl655_parallel.rs"]
mod cl655_parallel;
#[path = "cl656_handoff.rs"]
mod cl656_handoff;
#[path = "cl657_outcome.rs"]
mod cl657_outcome;

#[checklist_test_pg::pg_test]
async fn cl_651_coordination_waits_lifecycle_handoff_and_boundaries() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass33Env::new_pair().await;
    cl651_waits::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_653_triage_overview_mixed_states_review_moves_deltas_and_permissions() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass33Env::new_pair().await;
    cl653_overview::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_654_reservations_preview_overlaps_lanes_privacy_triage_and_atomic_scope() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass33Env::new_pair().await;
    cl654_reservations::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_656_handoff_prepare_facts_lifecycle_privacy_and_boundaries() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass33Env::new_pair().await;
    cl656_handoff::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_652_wait_notices_preview_send_dedup_recheck_and_boundaries() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass33Env::new_pair().await;
    cl652_notices::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_655_parallel_suggest_groups_conflicts_reviewers_accepted_and_freshness() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass33Env::new_pair().await;
    cl655_parallel::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_657_triage_outcome_buckets_carried_checks_unblocked_notices_and_deltas() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass33Env::new_pair().await;
    cl657_outcome::run(&env, &mut mcp_a, &mut mcp_b).await;
}

mod cl1075;
mod cl1078;
