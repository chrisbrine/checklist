//! Pass 39 (CL-725) related and duplicate work discovery integration suite over PostgreSQL 19.
pub(crate) use checklist_difftest_support::identity as identity_fixture;
mod server {
    pub(crate) use checklist_difftest_support::https::start_minimal_https as start;
}

#[path = "benchmark.rs"]
mod benchmark;
#[path = "corpus.rs"]
mod corpus;
#[path = "env.rs"]
mod env;
#[path = "security.rs"]
mod security;

#[checklist_test_pg::pg_test]
async fn cl_725_representative_corpus_evidence_and_classification() {
    let (env, mut mcp_a, _) = env::Cl725Env::start().await;
    corpus::run(&env, &mut mcp_a).await;
}

#[checklist_test_pg::pg_test]
async fn cl_725_grants_restricted_evidence_revocation_deleted_and_provenance() {
    let (env, mut mcp_a, mut mcp_b) = env::Cl725Env::start().await;
    security::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_725_retrieval_quality_p95_benchmark_and_zero_mutation() {
    let (env, mut mcp_a, _) = env::Cl725Env::start().await;
    benchmark::run(&env, &mut mcp_a).await;
}
