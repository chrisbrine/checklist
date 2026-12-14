use super::{
    board::WORKFLOW_REVIEW_BODY, client::AgentClient, metrics::WorkflowRun,
    seed_lifecycle::build_pass_assessment, worker_flows::SubmittedState,
};
use serde_json::{Value, json};

pub(super) async fn run_review(
    reviewer: &mut AgentClient,
    project_id: &str,
    submitted: &SubmittedState,
) -> WorkflowRun {
    let mut steps = Vec::new();
    let (claim, post_cursor) =
        prepare_and_claim_review(reviewer, project_id, submitted, &mut steps).await;
    let (rctx, s4) = reviewer
        .call_tool(
            "review_context",
            "review_context",
            json!({
                "project_id": project_id, "task_id": submitted.task_id,
                "review_request_id": submitted.review_request_id,
                "target_manifest_id": submitted.manifest_id, "gate": "review",
            }),
        )
        .await;
    steps.push(s4);
    append_evidence_and_verdict(
        reviewer,
        project_id,
        submitted,
        (&claim, &post_cursor),
        &rctx,
        &mut steps,
    )
    .await;
    WorkflowRun {
        id: "review".to_owned(),
        group: "review".to_owned(),
        primary_role: "reviewer".to_owned(),
        steps,
    }
}

async fn prepare_and_claim_review(
    reviewer: &mut AgentClient,
    project_id: &str,
    submitted: &SubmittedState,
    steps: &mut Vec<super::metrics::StepSample>,
) -> (Value, Value) {
    let (_, s1) = reviewer
        .call_tool(
            "review_prepare",
            "review_prepare",
            json!({
                "project_id": project_id, "task_id": submitted.task_id,
                "review_request_id": submitted.review_request_id,
                "target_manifest_id": submitted.manifest_id,
                "gate": "review", "provider": "codex",
            }),
        )
        .await;
    steps.push(s1);
    let (ctx, s2) = reviewer
        .call_tool(
            "task_context_pre_claim",
            "task_context",
            json!({
                "project_id": project_id, "task_id": submitted.task_id,
                "detail_level": "summary",
            }),
        )
        .await;
    steps.push(s2);
    let (claim_res, s3) = reviewer
        .call_tool(
            "work_claim_review",
            "work_claim",
            json!({
                "project_id": project_id, "task_id": submitted.task_id,
                "expected_revision": ctx["task"]["revision"],
                "phase": "review", "review_request_id": submitted.review_request_id,
                "target_manifest_id": submitted.manifest_id, "gate": "review",
                "direction_cursor": ctx["direction_cursor"],
            }),
        )
        .await;
    steps.push(s3);
    let (post_ctx, s4_ctx) = reviewer
        .call_tool(
            "task_context_post_claim",
            "task_context",
            json!({
                "project_id": project_id, "task_id": submitted.task_id,
                "detail_level": "summary",
            }),
        )
        .await;
    steps.push(s4_ctx);
    (
        claim_res["data"].clone(),
        post_ctx["direction_cursor"].clone(),
    )
}

async fn append_evidence_and_verdict(
    reviewer: &mut AgentClient,
    project_id: &str,
    submitted: &SubmittedState,
    (claim, cursor): (&Value, &Value),
    rctx: &Value,
    steps: &mut Vec<super::metrics::StepSample>,
) {
    let (ev, s5) = reviewer
        .call_tool(
            "review_evidence_add",
            "review_evidence_add",
            json!({
                "project_id": project_id, "attempt_id": claim["id"],
                "claim_token": claim["claim_token"],
                "title": "Synthetic independent review evidence",
                "body": WORKFLOW_REVIEW_BODY,
            }),
        )
        .await;
    steps.push(s5);
    let ev_ref = json!({"artifact_id": ev["data"]["id"], "sha256": ev["data"]["sha256"]});
    let assessment =
        build_pass_assessment(&rctx["review_contract"], &submitted.manifest_id, &ev_ref);
    let (recorded, s6) = reviewer
        .call_tool(
            "review_record_pass",
            "review_record",
            json!({
                "project_id": project_id, "attempt_id": claim["id"],
                "claim_token": claim["claim_token"],
                "review_request_id": submitted.review_request_id,
                "target_manifest_id": submitted.manifest_id,
                "gate": "review", "verdict": "pass", "checks": [],
                "direction_cursor": cursor,
                "review_assessment": assessment,
                "final_report": "Synthetic independent review passed all criteria.",
            }),
        )
        .await;
    assert_eq!(recorded["data"]["verdict"], "pass");
    assert_eq!(
        recorded["data"]["completion"]["completed"], true,
        "review pass must complete ticket to Done: {recorded}"
    );
    steps.push(s6);
}
