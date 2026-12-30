//! Pass 34 (CL-T160) proof, evidence, ranged read, rubric, preflight and closeout suite over PostgreSQL 19.
pub use checklist_difftest_support::identity as identity_fixture;
pub(crate) use checklist_difftest_support::s3_stub as s3_stub;

#[path = "pass34/harness.rs"]
mod harness;
#[path = "pass34/cl325_evidence_dir.rs"]
mod cl325_evidence_dir;
#[path = "pass34/cl326_closeout.rs"]
mod cl326_closeout;
#[path = "pass34/cl439_proofs.rs"]
mod cl439_proofs;
#[path = "pass34/cl562_ranged_reads.rs"]
mod cl562_ranged_reads;
#[path = "pass34/cl607_external_ref.rs"]
mod cl607_external_ref;
#[path = "pass34/cl658_submit_prepare.rs"]
mod cl658_submit_prepare;
#[path = "pass34/cl659_review_prepare.rs"]
mod cl659_review_prepare;
#[path = "pass34/cl660_validate.rs"]
mod cl660_validate;
#[path = "pass34/cl707_rubric_cite.rs"]
mod cl707_rubric_cite;

#[checklist_test_pg::pg_test]
async fn cl_439_required_proof_types_and_enforcement() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl439_proofs::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_325_attempt_evidence_workspace_and_warnings() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl325_evidence_dir::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_562_ranged_reads_integrity_and_failure_context() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl562_ranged_reads::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_607_external_reference_sparse_file_inspection_and_retention() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl607_external_ref::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_707_rubric_check_runner_citation_and_ambiguity() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl707_rubric_cite::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_658_work_submit_prepare_round_trip_and_blockers() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl658_submit_prepare::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_659_review_prepare_assessment_template_and_invalidation() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl659_review_prepare::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_660_work_validate_preflight_zero_mutation_and_batches() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl660_validate::run(&env, &mut mcp_a, &mut mcp_b).await;
}

#[checklist_test_pg::pg_test]
async fn cl_326_ticket_closeout_obligations_sessions_and_notes() {
    let (env, mut mcp_a, mut mcp_b) = harness::Pass34Env::new_pair().await;
    cl326_closeout::run(&env, &mut mcp_a, &mut mcp_b).await;
}
