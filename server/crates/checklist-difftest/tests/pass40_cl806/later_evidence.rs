//! Live PG 19 + HTTPS MCP regressions for CL-806 `REVIEW_TARGET_MISMATCH` guidance
//! on post-submit ticket attachments vs managed reviewer reports (`review_evidence_add`).

use super::env::{Cl806Env, ReviewClaim, SubmittedTarget};
use crate::suite_pass40_cl806::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

pub(crate) async fn verify_later_evidence_mismatch_and_recovery(env: &Cl806Env) {
    let mut impl_mcp = env.mcp(&env.implementer);
    let task_id = env
        .create_ready_ticket("CL806-4", "Later XML evidence target mismatch")
        .await;
    let target = env
        .submit_ticket(
            &mut impl_mcp,
            &task_id,
            "submitted.log",
            "submitted-proof\n",
        )
        .await;
    // Post-submit ticket attachment (like HEIR-913's later EditMode XML): NOT in frozen manifest.
    let later = env
        .attach_text(
            &mut impl_mcp,
            &task_id,
            "later-editmode.xml",
            "<test-run passed=\"66\" failed=\"1\"/>\n",
        )
        .await;

    let mut rev_mcp = env.mcp(&env.reviewer);
    let claim = env.claim_review(&mut rev_mcp, &target).await;
    assert_eligible_contains(&claim.post_ctx, &target.artifact_id, true);
    assert_eligible_contains(&claim.post_ctx, &later.0, false);

    let cursor = claim.post_ctx["direction_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let contract_sha = claim.post_ctx["review_contract"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();

    let bad_reject = reject_payload(
        &target,
        &claim,
        &cursor,
        vec![json!({"artifact_id": later.0, "sha256": later.1})],
    );
    assert_validate_reports_later_evidence_guidance(env, &mut rev_mcp, &bad_reject).await;
    assert_record_reject_reports_later_evidence_guidance(env, &mut rev_mcp, &bad_reject).await;
    assert_pass_assessment_unbound_guidance(
        env,
        &mut rev_mcp,
        (&target, &claim, &cursor, &contract_sha),
        (&later.0, &later.1),
    )
    .await;
    assert_managed_report_recovery(env, &mut rev_mcp, &target, &claim, &cursor, &later).await;
}

async fn assert_managed_report_recovery(
    env: &Cl806Env,
    rev_mcp: &mut Mcp,
    target: &SubmittedTarget,
    claim: &ReviewClaim,
    cursor: &str,
    (later_id, later_sha): &(String, String),
) {
    let body =
        format!("Observed 1 failure in post-submit attachment {later_id} (sha256 {later_sha}).");
    let (report_id, report_sha) = env
        .add_report(
            rev_mcp,
            claim,
            "HEIR-913 style later-XML review report",
            &body,
        )
        .await;
    let refreshed = env
        .ok(rev_mcp, "review_context", target.context_args())
        .await;
    assert_eligible_contains(&refreshed, &target.artifact_id, true);
    assert_eligible_contains(&refreshed, &report_id, true);
    assert_eligible_contains(&refreshed, later_id, false);

    let good_reject = reject_payload(
        target,
        claim,
        cursor,
        vec![
            json!({"artifact_id": report_id, "sha256": report_sha}),
            json!({"artifact_id": target.artifact_id, "sha256": target.artifact_sha}),
        ],
    );
    let preflight = env
        .ok(
            rev_mcp,
            "work_validate",
            json!({"project_id": PROJECT, "operation": "review_record", "payload": good_reject}),
        )
        .await;
    assert_eq!(preflight["valid"], true, "{preflight}");
    let recorded = env.ok(rev_mcp, "review_record", good_reject).await;
    assert_eq!(recorded["data"]["verdict"], "reject");
    assert_eq!(recorded["data"]["findings"].as_array().unwrap().len(), 1);
}

fn assert_eligible_contains(ctx: &Value, artifact_id: &str, expected: bool) {
    let found = ctx["review_evidence_requirements"]["eligible_evidence"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|row| row["artifact_id"] == artifact_id);
    assert_eq!(
        found, expected,
        "eligible_evidence check for {artifact_id}: {ctx}"
    );
}

fn reject_payload(
    target: &SubmittedTarget,
    claim: &ReviewClaim,
    cursor: &str,
    evidence_refs: Vec<Value>,
) -> Value {
    json!({
        "project_id": PROJECT,
        "attempt_id": claim.attempt_id,
        "claim_token": claim.claim_token,
        "review_request_id": target.request_id,
        "target_manifest_id": target.manifest_id,
        "gate": "review",
        "direction_cursor": cursor,
        "verdict": "reject",
        "findings": [{
            "client_ref": "f-later-xml",
            "severity": "blocking",
            "description": "Layout overflow reproduced in test XML.",
            "evidence_refs": evidence_refs,
        }],
    })
}

async fn assert_validate_reports_later_evidence_guidance(
    env: &Cl806Env,
    rev_mcp: &mut Mcp,
    payload: &Value,
) {
    let validated = env
        .ok(
            rev_mcp,
            "work_validate",
            json!({"project_id": PROJECT, "operation": "review_record", "payload": payload}),
        )
        .await;
    assert_eq!(validated["valid"], false, "{validated}");
    let issue = validated["issues"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["code"] == "REVIEW_TARGET_MISMATCH")
        .unwrap_or_else(|| panic!("expected REVIEW_TARGET_MISMATCH issue: {validated}"));
    let msg = issue["message"].as_str().unwrap_or_default();
    assert!(msg.contains("frozen target manifest"), "{issue}");
    assert!(msg.contains("review_evidence_add"), "{issue}");
    assert_eq!(issue["next_step"]["tool"], "review_evidence_add", "{issue}");
}

async fn assert_record_reject_reports_later_evidence_guidance(
    env: &Cl806Env,
    rev_mcp: &mut Mcp,
    payload: &Value,
) {
    let err = env.err(rev_mcp, "review_record", payload.clone()).await;
    assert_eq!(err["error"]["code"], "REVIEW_TARGET_MISMATCH", "{err}");
    let details = &err["error"]["details"];
    assert_eq!(
        details["reason"], "attachment_not_in_target_manifest",
        "{err}"
    );
    assert_eq!(
        details["accepted_sources"],
        json!(["frozen_target_manifest", "review_evidence_add"]),
        "{err}"
    );
    let msg = details["message"].as_str().unwrap_or_default();
    assert!(msg.contains("frozen target manifest"), "{err}");
    assert!(msg.contains("review_evidence_add"), "{err}");
    assert!(
        details["next_step"]
            .as_str()
            .unwrap_or_default()
            .contains("review_evidence_add"),
        "{err}"
    );
}

async fn assert_pass_assessment_unbound_guidance(
    env: &Cl806Env,
    rev_mcp: &mut Mcp,
    (target, claim, cursor, contract_sha): (&SubmittedTarget, &ReviewClaim, &str, &str),
    (later_id, later_sha): (&str, &str),
) {
    let (rep_id, rep_sha) = env
        .add_report(
            rev_mcp,
            claim,
            "Unbound pass probe",
            "Temporary report to test unbound assessment ref.",
        )
        .await;
    let rep_ref = json!({"artifact_id": rep_id, "sha256": rep_sha});
    let later_ref = json!({"artifact_id": later_id, "sha256": later_sha});
    let err = env
        .err(
            rev_mcp,
            "review_record",
            pass_probe_payload(target, claim, cursor, contract_sha, &rep_ref, &later_ref),
        )
        .await;
    assert_eq!(err["error"]["code"], "REVIEW_EVIDENCE_MISSING", "{err}");
    let ambig = &err["error"]["details"]["ambiguous_references"][0];
    assert_eq!(ambig["reason"], "unbound_to_manifest", "{err}");
    let msg = ambig["message"].as_str().unwrap_or_default();
    assert!(msg.contains("review_evidence_add"), "{err}");
    assert!(msg.contains("attachment_add"), "{err}");
}

fn pass_probe_payload(
    target: &SubmittedTarget,
    claim: &ReviewClaim,
    cursor: &str,
    contract_sha: &str,
    rep_ref: &Value,
    later_ref: &Value,
) -> Value {
    json!({
        "project_id": PROJECT,
        "attempt_id": claim.attempt_id,
        "claim_token": claim.claim_token,
        "review_request_id": target.request_id,
        "target_manifest_id": target.manifest_id,
        "gate": "review",
        "direction_cursor": cursor,
        "verdict": "pass",
        "review_assessment": {
            "target_manifest_id": target.manifest_id,
            "contract_sha256": contract_sha,
            "acceptance": [{
                "requirement_id": "acceptance:0",
                "result": "pass",
                "rationale": "Probe unbound attachment ref.",
                "evidence_refs": [rep_ref.clone(), later_ref.clone()],
            }],
            "project_requirements": [],
            "evidence_refs": [rep_ref.clone(), later_ref.clone()],
            "instruction_coverage": [],
            "all_applicable_project_requirements_assessed": true,
            "additional_requirements": [],
        },
    })
}
