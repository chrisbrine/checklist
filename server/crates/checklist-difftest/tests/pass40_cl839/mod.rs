//! Pass 40 (CL-839): Live PostgreSQL 19 + HTTPS MCP regression tests for:
//! 1. Verified Claude conversation continuity (session, active claims, and Triage role
//!    preserved across compaction re-enrollment without takeover, while unrelated
//!    conversations and subagents cannot inherit claims or Triage authority).
//! 2. `STALE_CLAIM` cause differentiation (`another_holder`,
//!    `same_conversation_new_session`, `ended_attempt`, `stale_token`) and fitting
//!    MCP recovery next-step guidance without leaking credentials.

pub(crate) use checklist_difftest_support::identity as identity_fixture;
pub(crate) use checklist_difftest_support::https as pass36_https;
pub(crate) use checklist_difftest_support::s3_stub as s3_stub;

#[path = "continuity.rs"]
mod continuity;
#[path = "env.rs"]
mod env;
#[path = "stale_capture.rs"]
mod stale_capture;
#[path = "stale_claim.rs"]
mod stale_claim;
#[path = "stale_tools.rs"]
mod stale_tools;

#[checklist_test_pg::pg_test]
async fn cl839_verified_same_conversation_keeps_session_claims_and_triage_role() {
    let Some(mut env) = env::Cl839Env::try_start().await else {
        return;
    };
    continuity::run_continuity_and_isolation(&mut env).await;
}

#[checklist_test_pg::pg_test]
async fn cl839_stale_claim_distinguishes_all_three_causes_and_guides_recovery() {
    let Some(mut env) = env::Cl839Env::try_start().await else {
        return;
    };
    stale_claim::run_stale_claim_causes(&mut env).await;
}

#[checklist_test_pg::pg_test]
async fn cl839_stale_claim_covers_release_submit_review_and_source_capture() {
    let Some(mut env) = env::Cl839Env::try_start().await else {
        return;
    };
    stale_tools::run_stale_claim_across_tools(&mut env).await;
}
