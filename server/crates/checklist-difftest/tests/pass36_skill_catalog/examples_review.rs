//! Live isolated-server execution of review examples, server-generated `review_prepare`
//! provider prompt audits (`claude`, `codex`, `gemini`), and review refusals for CL-662.

use super::{
    catalog::CatalogSnapshot,
    examples_bulk::{ExpectRecovery, assert_refusal_recovery},
    harness::{SkillCatalogEnv, TASK_REVIEW},
    prompt_audit::audit_generated_review_prompt,
};
use crate::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

/// (h) Review: `review_prepare` for `claude`, `codex`, `gemini` (auditing every server-generated
/// prompt against the live catalog!), `REVIEW_INDEPENDENCE` refusal for contributor, `INVALID_INPUT`
/// naming missing `provider`, then full independent review -> `Done`.
pub(crate) async fn run_review_examples(
    env: &SkillCatalogEnv,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    target: (&str, &str),
    catalog: &CatalogSnapshot,
) {
    audit_all_review_prepare_providers(env, mcp_b, target, catalog).await;
    let rev = verify_contributor_self_review_refused(env, mcp_a, mcp_b, target).await;
    let (claim_id, tok, post, rev_ev) =
        claim_and_attach_review_report(env, mcp_b, target, rev).await;
    record_pass_verdict_and_verify_done(env, mcp_b, target, (&claim_id, &tok), (&post, &rev_ev))
        .await;
}

async fn audit_all_review_prepare_providers(
    env: &SkillCatalogEnv,
    mcp_b: &mut Mcp,
    (manifest_id, rr_id): (&str, &str),
    catalog: &CatalogSnapshot,
) {
    let missing_provider = env
        .err(
            mcp_b,
            "review_prepare",
            json!({
                "project_id": PROJECT, "task_id": TASK_REVIEW,
                "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await;
    assert_eq!(
        missing_provider["error"]["code"], "INVALID_INPUT",
        "{missing_provider}"
    );
    assert_eq!(
        missing_provider["error"]["details"]["field"], "provider",
        "{missing_provider}"
    );

    for provider in ["claude", "codex", "gemini"] {
        let prepared = env
            .ok(
                mcp_b,
                "review_prepare",
                json!({
                    "project_id": PROJECT, "task_id": TASK_REVIEW,
                    "review_request_id": rr_id, "target_manifest_id": manifest_id,
                    "gate": "review", "provider": provider
                }),
            )
            .await;
        assert_eq!(prepared["launch_available"], false, "{prepared}");
        assert_eq!(prepared["claim_acquired"], false, "{prepared}");
        let instruction = prepared["instruction"]
            .as_str()
            .expect("generated instruction");
        let findings = audit_generated_review_prompt(provider, instruction, catalog);
        assert!(
            findings.is_empty(),
            "drift in server review_prepare({provider}): {findings:#?}"
        );
    }
}

async fn verify_contributor_self_review_refused(
    env: &SkillCatalogEnv,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    (manifest_id, rr_id): (&str, &str),
) -> i64 {
    let rev = env
        .ok(
            mcp_b,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_REVIEW}),
        )
        .await["revision"]
        .as_i64()
        .unwrap();
    let self_review = env
        .err(
            mcp_a,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_REVIEW, "phase": "review",
                "expected_revision": rev, "review_request_id": rr_id,
                "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await;
    assert_refusal_recovery(
        &self_review,
        ExpectRecovery {
            code: "REVIEW_INDEPENDENCE",
            write_outcome: "terminal_failure",
            retryable: false,
            intent_policy: "do_not_retry",
            next_tool: None,
        },
    );
    rev
}

async fn claim_and_attach_review_report(
    env: &SkillCatalogEnv,
    mcp_b: &mut Mcp,
    (manifest_id, rr_id): (&str, &str),
    rev: i64,
) -> (String, String, Value, Value) {
    let pre = env
        .ok(
            mcp_b,
            "review_context",
            json!({
                "project_id": PROJECT, "task_id": TASK_REVIEW,
                "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await;
    assert_eq!(pre["review_contract"]["manifest_id"], manifest_id, "{pre}");

    let rclaim = env
        .ok(
            mcp_b,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_REVIEW, "phase": "review",
                "expected_revision": rev, "review_request_id": rr_id,
                "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await["data"]
        .clone();
    let (claim_id, tok) = (
        rclaim["id"].as_str().unwrap().to_owned(),
        rclaim["claim_token"].as_str().unwrap().to_owned(),
    );

    let post = env
        .ok(
            mcp_b,
            "review_context",
            json!({
                "project_id": PROJECT, "task_id": TASK_REVIEW,
                "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review"
            }),
        )
        .await;
    let rev_ev = env
        .ok(
            mcp_b,
            "review_evidence_add",
            json!({
                "project_id": PROJECT, "attempt_id": claim_id, "claim_token": tok,
                "title": "P36-4 review report", "body": "Independent verification passed."
            }),
        )
        .await["data"]
        .clone();
    (claim_id, tok, post, rev_ev)
}

async fn record_pass_verdict_and_verify_done(
    env: &SkillCatalogEnv,
    mcp_b: &mut Mcp,
    (manifest_id, rr_id): (&str, &str),
    (claim_id, tok): (&str, &str),
    (post, rev_ev): (&Value, &Value),
) {
    let ev_refs = json!([{"artifact_id": rev_ev["id"], "sha256": rev_ev["sha256"]}]);
    let contract = &post["review_contract"];
    let recorded = env
        .ok(
            mcp_b,
            "review_record",
            json!({
                "project_id": PROJECT, "attempt_id": claim_id, "claim_token": tok,
                "review_request_id": rr_id, "target_manifest_id": manifest_id, "gate": "review",
                "verdict": "pass", "final_report": "Verified P36-4 end-to-end.",
                "direction_cursor": post["direction_cursor"],
                "checks": [{"name": "independent_review", "result": "passed", "evidence_refs": ev_refs}],
                "review_assessment": {
                    "target_manifest_id": manifest_id,
                    "contract_sha256": contract["sha256"],
                    "acceptance": fill_rows(&contract["acceptance"], &ev_refs),
                    "project_requirements": fill_rows(&contract["project_requirements"], &ev_refs),
                    "evidence_refs": ev_refs,
                    "instruction_coverage": contract["project_instruction_refs"],
                    "all_applicable_project_requirements_assessed": true,
                    "additional_requirements": []
                }
            }),
        )
        .await["data"]
        .clone();
    assert_eq!(recorded["verdict"], "pass", "{recorded}");

    let done = env
        .ok(
            mcp_b,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_REVIEW}),
        )
        .await;
    assert_eq!(done["status_category"], "done", "{done}");
}

fn fill_rows(rows: &Value, ev_refs: &Value) -> Vec<Value> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|row| {
            json!({
                "requirement_id": row["id"],
                "result": "pass",
                "rationale": "Verified in CL-662 isolated server check.",
                "evidence_refs": ev_refs
            })
        })
        .collect()
}
