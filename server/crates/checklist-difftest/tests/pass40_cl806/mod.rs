//! Pass 40 (CL-806): Formal reviewer tool authorization parity (`attachment_list` vs
//! `attachment_read`, multi-review second `review_context`, HEIR-912 post-claim `review_context`
//! and `history_list`) and frozen-target vs later-evidence `REVIEW_TARGET_MISMATCH` guidance.

pub(crate) use checklist_difftest_support::identity as identity_fixture;
pub(crate) use checklist_difftest_support::https as pass36_https;
pub(crate) use checklist_difftest_support::s3_stub as s3_stub;

#[path = "auth_cases.rs"]
mod auth_cases;
#[path = "env.rs"]
mod env;
#[path = "later_evidence.rs"]
mod later_evidence;
#[path = "setup.rs"]
mod setup;

use checklist_api_registry::registry::catalog_capabilities;
use std::path::Path;

#[checklist_test_pg::pg_test]
fn cl806_offline_reviewer_catalog_parity_and_skill_guidance() {
    let reviewer = catalog_capabilities("reviewer");
    let worker = catalog_capabilities("worker");
    for tool in [
        "attachment_list",
        "attachment_read",
        "attachment_read_release",
    ] {
        assert!(reviewer.contains(tool), "reviewer missing {tool}");
        assert!(worker.contains(tool), "worker missing {tool}");
    }
    assert!(!reviewer.contains("backup_create"));
    assert!(!reviewer.contains("attachment_cleanup_preview"));

    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    for (rel, terms) in [
        (
            "skills/checklist/references/review-evidence.md",
            &[
                "attachment_list",
                "attachment_read",
                "REVIEW_TARGET_MISMATCH",
                "frozen target manifest",
                "review_evidence_add",
                "attachment_add",
            ][..],
        ),
        (
            "skills/checklist/references/reviewer-guide.md",
            &[
                "attachment_list",
                "attachment_read",
                "REVIEW_TARGET_MISMATCH",
                "review_evidence_add",
                "attachment_add",
                "eligible_evidence",
            ][..],
        ),
    ] {
        let bytes = std::fs::read(root.join(rel)).expect(rel);
        assert!(bytes.len() <= 4096, "{rel} exceeds 4096 B: {}", bytes.len());
        let text = String::from_utf8(bytes).expect(rel);
        for term in terms {
            assert!(text.contains(term), "{rel} missing guidance term: {term}");
        }
    }
}

#[tokio::test]
async fn cl806_live_reviewer_attachment_list_matches_attachment_read() {
    let Some(env) = env::Cl806Env::start().await else {
        return;
    };
    auth_cases::verify_attachment_list_parity(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl806_live_multi_review_and_post_claim_context_in_same_session() {
    let Some(env) = env::Cl806Env::start().await else {
        return;
    };
    auth_cases::verify_multi_review_and_post_claim_context(&env).await;
}

#[checklist_test_pg::pg_test]
async fn cl806_live_later_evidence_target_mismatch_guidance_and_recovery() {
    let Some(env) = env::Cl806Env::start().await else {
        return;
    };
    later_evidence::verify_later_evidence_mismatch_and_recovery(&env).await;
}
