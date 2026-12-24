//! Pass 40 (CL-731): Packaged recovery decision trees and end-to-end success/refusal
//! verification across all seven failure symptoms (offline + live PostgreSQL 19).

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass36_support/https.rs"]
mod pass36_https;
#[path = "workflow_effort/s3_stub.rs"]
mod s3_stub;

#[path = "pass40_cl731/claims_ops.rs"]
mod claims_ops;
#[path = "pass40_cl731/coord_review.rs"]
mod coord_review;
#[path = "pass40_cl731/harness.rs"]
mod harness;
#[path = "pass40_cl731/offline.rs"]
mod offline;
#[path = "pass40_cl731/packaged.rs"]
mod packaged;
#[path = "pass40_cl731/requests_scope.rs"]
mod requests_scope;
#[path = "pass40_cl731/seed.rs"]
mod seed;

/// Always runs (no PG 19 needed): audits the packaged `recovery*.md` decision trees,
/// budgets, links, anchors, JSON examples, stale `tool_catalog` drift/reconnect
/// guidance, and server `recovery`/`reconciliation` precedence without secret leaks.
#[test]
fn cl731_packaged_recovery_trees_and_offline_contracts() {
    let calls = packaged::audit_packaged_recovery_docs();
    assert!(calls.len() >= 10, "expected packaged tool call examples");
    offline::run_stale_catalog_and_recovery_precedence();
}

/// Live PostgreSQL 19 + HTTPS MCP: verifies every packaged `recovery*.md` JSON example
/// against live `tools/list` schemas and exercises Symptoms 1–3 (still-running writer,
/// cooperative handoff, reasoned takeover, lost `claim_token`, and admitted replay).
#[tokio::test]
async fn cl731_live_claims_tokens_handoff_takeover_and_replay_idempotency() {
    let Some(env) = harness::RecoveryEnv::try_start().await else {
        return;
    };
    let live_tools = env.list_tools(&env.worker_a).await;
    let calls = packaged::audit_packaged_recovery_docs();
    packaged::validate_examples_against_live_catalog(&calls, &live_tools);
    claims_ops::run_still_running_handoff_and_takeover(&env).await;
    claims_ops::run_lost_claim_token_recovery(&env).await;
    claims_ops::run_timeout_unknown_outcome_and_replay_idempotency(&env).await;
}

/// Live PostgreSQL 19 + HTTPS MCP + ObjectStack: exercises Symptoms 4–7 (acknowledged
/// unanswered requests, partial review return preserving passing cases, stale-arg
/// refusal, and ambiguous/unregistered `project_resolve` without guessed workspaces).
#[tokio::test]
async fn cl731_live_requests_partial_review_catalog_and_project_scope() {
    let Some(env) = harness::RecoveryEnv::try_start().await else {
        return;
    };
    requests_scope::run_acknowledged_unanswered_requests(&env).await;
    coord_review::run_partial_review_return_and_carried_recheck(&env).await;
    requests_scope::run_live_catalog_and_project_resolution(&env).await;
}
