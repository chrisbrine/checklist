//! Pass 39 (CL-725) related and duplicate work discovery integration suite over PostgreSQL 19.
#![cfg(feature = "assembled-3i")]

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass32/server.rs"]
mod server;

#[path = "pass39_cl725/benchmark.rs"]
mod benchmark;
#[path = "pass39_cl725/corpus.rs"]
mod corpus;
#[path = "pass39_cl725/env.rs"]
mod env;
#[path = "pass39_cl725/security.rs"]
mod security;

#[tokio::test]
async fn cl_725_representative_corpus_evidence_and_classification() {
    let (env, mut mcp_a, _) = env::Cl725Env::start().await;
    corpus::run(&env, &mut mcp_a).await;
}

#[tokio::test]
async fn cl_725_grants_restricted_evidence_revocation_deleted_and_provenance() {
    let (env, mut mcp_a, mut mcp_b) = env::Cl725Env::start().await;
    security::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[tokio::test]
async fn cl_725_retrieval_quality_p95_benchmark_and_zero_mutation() {
    let (env, mut mcp_a, _) = env::Cl725Env::start().await;
    benchmark::run(&env, &mut mcp_a).await;
}
