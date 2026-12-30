//! Seeds live visibility signals (owner direction, pending approval request, blocking
//! review finding, and attachment evidence) and asserts they stay visible on warm paths.

use super::live_env::{LiveEnv, TASK_MAIN, TASK_TAGGED, TRIAGE_MAIN};
use crate::suite_pass40_cl730::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::{Value, json};

pub(crate) struct VisibilityIds {
    pub(crate) direction_id: String,
    pub(crate) approval_request_id: String,
    pub(crate) finding_description: &'static str,
    pub(crate) manifest_id: String,
    pub(crate) evidence_attachment_id: String,
    pub(crate) evidence_sha256: String,
}

struct SubmittedTarget {
    manifest_id: String,
    review_request_id: String,
    attachment_id: String,
    sha256: String,
}

pub(crate) async fn seed_triage_and_visibility(
    env: &LiveEnv,
    worker: &mut Mcp,
    reviewer: &mut Mcp,
) -> VisibilityIds {
    start_triage_with_members(env, worker).await;
    let target = submit_task_main(env, worker).await;
    let finding_description = reject_with_blocking_finding(env, reviewer, &target).await;
    let req = env
        .ok(
            worker,
            "human_request_create",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_MAIN,
                "title": "Approve warm-read rollout",
                "explanation": "Confirm warm context reuse rollout.",
                "blocking": true,
                "questions": [{"id": "approve", "prompt": "Approve rollout?", "type": "approval", "required": true}]
            }),
        )
        .await;
    let approval_request_id = req["data"]["id"].as_str().expect("request id").to_owned();
    let direction_id = env
        .seed_owner_direction(TASK_MAIN, "Owner direction: keep warm reads truthful")
        .await;
    VisibilityIds {
        direction_id,
        approval_request_id,
        finding_description,
        manifest_id: target.manifest_id,
        evidence_attachment_id: target.attachment_id,
        evidence_sha256: target.sha256,
    }
}

async fn start_triage_with_members(env: &LiveEnv, worker: &mut Mcp) {
    env.ok(
        worker,
        "triage_orchestrate",
        json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN, "action": "start", "expected_revision": 1}),
    )
    .await;
    for n in 1..=12 {
        let tid = format!("cl730-task-{n:02}");
        let tr_rev = env
            .ok(
                worker,
                "triage_list",
                json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN}),
            )
            .await["groups"][0]["revision"]
            .as_i64()
            .unwrap();
        env.ok(
            worker,
            "group_membership",
            json!({"project_id": PROJECT, "group_id": TRIAGE_MAIN, "task_id": tid, "action": "add", "expected_revision": tr_rev}),
        )
        .await;
    }
}

async fn submit_task_main(env: &LiveEnv, worker: &mut Mcp) -> SubmittedTarget {
    let claim = env
        .ok(
            worker,
            "work_claim",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN, "expected_revision": 1, "phase": "implementation", "policy_revision": 1}),
        )
        .await["data"]
        .clone();
    let (attachment_id, sha256) = env
        .seed_attachment(
            TASK_MAIN,
            "cl730-evidence.md",
            "Measured byte comparison report for CL-730.",
        )
        .await;
    checkpoint_with_attachment(env, worker, &claim, (&attachment_id, &sha256)).await;
    let ctx = env
        .ok(
            worker,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN}),
        )
        .await;
    let ev_ref = json!({"artifact_id": attachment_id, "sha256": sha256});
    let sub = env
        .ok(
            worker,
            "work_submit",
            json!({
                "project_id": PROJECT,
                "attempt_id": claim["id"],
                "claim_token": claim["claim_token"],
                "expected_revision": ctx["task"]["revision"],
                "direction_cursor": ctx["direction_cursor"],
                "acceptance_revision": ctx["source_revisions"]["acceptance_revision"],
                "evidence_manifest": {
                    "kind": "artifact",
                    "artifact_refs": [ev_ref],
                    "checks": [{"name": "cl730_schema", "result": "passed"}]
                },
                "acceptance_evidence": [{"item": 0, "evidence_refs": [{"kind": "attachment", "attachment_id": attachment_id, "sha256": sha256}]}]
            }),
        )
        .await["data"]
        .clone();
    SubmittedTarget {
        manifest_id: sub["manifest_id"].as_str().unwrap().to_owned(),
        review_request_id: sub["review_request_ids"][0].as_str().unwrap().to_owned(),
        attachment_id,
        sha256,
    }
}

async fn checkpoint_with_attachment(
    env: &LiveEnv,
    worker: &mut Mcp,
    claim: &Value,
    (attachment_id, sha256): (&str, &str),
) {
    env.ok(
        worker,
        "work_checkpoint",
        json!({
            "project_id": PROJECT,
            "attempt_id": claim["id"],
            "claim_token": claim["claim_token"],
            "progress": "Attached byte comparison report",
            "evidence_refs": [{
                "kind": "attachment",
                "id": attachment_id,
                "name": "cl730-evidence.md",
                "sha256": sha256
            }]
        }),
    )
    .await;
}

async fn reject_with_blocking_finding(
    env: &LiveEnv,
    reviewer: &mut Mcp,
    target: &SubmittedTarget,
) -> &'static str {
    let finding_desc = "Warm read must still surface blocking findings and attachment evidence";
    let (attempt_id, claim_token, direction_cursor) =
        claim_review_and_cursor(env, reviewer, target).await;
    let ev_ref = json!({"artifact_id": target.attachment_id, "sha256": target.sha256});
    env.ok(
        reviewer,
        "review_record",
        json!({
            "project_id": PROJECT,
            "attempt_id": attempt_id,
            "claim_token": claim_token,
            "review_request_id": target.review_request_id,
            "target_manifest_id": target.manifest_id,
            "gate": "review",
            "verdict": "reject",
            "final_report": "Verify warm visibility of findings and evidence",
            "direction_cursor": direction_cursor,
            "findings": [{
                "client_ref": "cl730-f1",
                "severity": "blocking",
                "description": finding_desc,
                "evidence_refs": [ev_ref]
            }]
        }),
    )
    .await;
    finding_desc
}

async fn claim_review_and_cursor(
    env: &LiveEnv,
    reviewer: &mut Mcp,
    target: &SubmittedTarget,
) -> (String, String, String) {
    let rev_num = env
        .ok(
            reviewer,
            "task_get",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN}),
        )
        .await["revision"]
        .as_i64()
        .unwrap();
    let rev_claim = env
        .ok(
            reviewer,
            "work_claim",
            json!({
                "project_id": PROJECT, "task_id": TASK_MAIN, "phase": "review",
                "expected_revision": rev_num, "review_request_id": target.review_request_id,
                "target_manifest_id": target.manifest_id, "gate": "review"
            }),
        )
        .await["data"]
        .clone();
    let rctx = env
        .ok(
            reviewer,
            "review_context",
            json!({
                "project_id": PROJECT, "task_id": TASK_MAIN,
                "review_request_id": target.review_request_id,
                "target_manifest_id": target.manifest_id, "gate": "review"
            }),
        )
        .await;
    (
        rev_claim["id"].as_str().unwrap().to_owned(),
        rev_claim["claim_token"].as_str().unwrap().to_owned(),
        rctx["direction_cursor"].as_str().unwrap().to_owned(),
    )
}

pub(crate) fn assert_warm_visibility(warm_ctx: &Value, vis: &VisibilityIds) {
    assert_eq!(
        warm_ctx["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"]),
        "expected all project context blocks unchanged on warm read: {warm_ctx}"
    );
    assert!(
        warm_ctx["unresolved_directions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == vis.direction_id),
        "owner direction missing on warm task_context: {warm_ctx}"
    );
    assert!(
        warm_ctx["pending_requests"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == vis.approval_request_id && r["blocking"] == true),
        "pending approval request missing on warm task_context: {warm_ctx}"
    );
    let findings = warm_ctx["unresolved_findings"].as_array().unwrap();
    assert!(
        findings
            .iter()
            .any(|f| f["description"] == vis.finding_description && f["severity"] == "blocking"),
        "blocking finding missing on warm task_context: {warm_ctx}"
    );
    assert!(
        warm_ctx["prior_handler"]["manifest_id"] == vis.manifest_id
            || warm_ctx["review_requests"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["target_manifest_id"] == vis.manifest_id)
            || warm_ctx["task"]["current_manifest_id"] == vis.manifest_id,
        "relevant submission manifest evidence missing on warm task_context: {warm_ctx}"
    );
}

pub(crate) fn assert_warm_resume_visibility(warm_resume: &Value, vis: &VisibilityIds) {
    assert_eq!(
        warm_resume["project"]["unchanged"],
        json!(["brief", "pinned_decisions", "policy"]),
        "expected unchanged blocks on warm work_resume: {warm_resume}"
    );
    let body = warm_resume.to_string();
    assert!(
        body.contains(&vis.direction_id),
        "owner direction missing on warm work_resume: {warm_resume}"
    );
    assert!(
        body.contains(&vis.approval_request_id),
        "pending approval missing on warm work_resume: {warm_resume}"
    );
    assert!(
        body.contains(&vis.evidence_attachment_id) && body.contains(&vis.evidence_sha256),
        "checkpoint attachment evidence missing on warm work_resume: {warm_resume}"
    );
}

pub(crate) async fn verify_refetch_invalidation_rules(
    env: &LiveEnv,
    worker: &mut Mcp,
    versions: &Value,
    triage_cursor: &str,
    changes_cursor: &str,
) {
    verify_tag_and_cold_recovery(env, worker, versions).await;
    verify_cursor_and_grant_invalidation(env, worker, versions, triage_cursor, changes_cursor)
        .await;
}

async fn verify_tag_and_cold_recovery(env: &LiveEnv, worker: &mut Mcp, versions: &Value) {
    let tagged = env
        .ok(
            worker,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_TAGGED, "context_versions": versions}),
        )
        .await;
    assert_eq!(tagged["project"]["unchanged"], json!([]), "{tagged}");
    assert!(
        tagged["project"]["pinned_decisions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == "p-sec"),
        "tag-scoped decision must return when tags differ: {tagged}"
    );

    let cold = env
        .ok(
            worker,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN}),
        )
        .await;
    assert!(cold["project"]["brief"].is_string());
    assert!(cold["project"]["pinned_decisions"].is_array());
    assert!(cold["project"]["policy"].is_object());
}

async fn verify_cursor_and_grant_invalidation(
    env: &LiveEnv,
    worker: &mut Mcp,
    versions: &Value,
    triage_cursor: &str,
    changes_cursor: &str,
) {
    let bad_ov = env
        .err(
            worker,
            "triage_overview",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN, "since_cursor": "expired-token", "changed_only": true}),
        )
        .await;
    assert_eq!(bad_ov["error"]["code"], "CURSOR_RESET", "{bad_ov}");

    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(&env.worker.issuer_id)
    .execute(&env.fixture.pool)
    .await
    .unwrap();

    let after_bump = env
        .ok(
            worker,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN, "context_versions": versions}),
        )
        .await;
    assert_eq!(
        after_bump["project"]["unchanged"],
        json!([]),
        "{after_bump}"
    );
    let reset_changes = env
        .err(
            worker,
            "changes_list",
            json!({"project_id": PROJECT, "task_id": TASK_MAIN, "cursor": changes_cursor, "start_from": "last_resume"}),
        )
        .await;
    assert_eq!(
        reset_changes["error"]["code"], "CURSOR_RESET",
        "{reset_changes}"
    );
    let reset_ov = env
        .err(
            worker,
            "triage_overview",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_MAIN, "since_cursor": triage_cursor, "changed_only": true}),
        )
        .await;
    assert_eq!(reset_ov["error"]["code"], "CURSOR_RESET", "{reset_ov}");
}
