use super::{
    board::WORKFLOW_ATTACHMENT_TEXT,
    client::AgentClient,
    metrics::{StepSample, WorkflowRun},
    seed_lifecycle::acceptance_evidence_rows,
};
use serde_json::{Value, json};

pub(super) struct ClaimState {
    pub(super) task_id: String,
    pub(super) attempt_id: String,
    pub(super) attempt_revision: i64,
    pub(super) claim_token: String,
    pub(super) acceptance_revision: i64,
}

pub(super) struct SubmittedState {
    pub(super) task_id: String,
    pub(super) review_request_id: String,
    pub(super) manifest_id: String,
}

pub(super) async fn run_resume_worker(
    worker: &mut AgentClient,
    project_id: &str,
    active_task_id: &str,
) -> WorkflowRun {
    let mut steps = Vec::new();
    let rev = read_resume_state(worker, project_id, active_task_id, &mut steps).await;
    takeover_and_checkpoint(worker, project_id, active_task_id, rev, &mut steps).await;
    WorkflowRun {
        id: "resume_worker".to_owned(),
        group: "resume".to_owned(),
        primary_role: "worker".to_owned(),
        steps,
    }
}

async fn read_resume_state(
    worker: &mut AgentClient,
    project_id: &str,
    active_task_id: &str,
    steps: &mut Vec<super::metrics::StepSample>,
) -> i64 {
    let (_, s1) = worker
        .call_tool("service_info", "service_info", json!({}))
        .await;
    steps.push(s1);
    let (_, s2) = worker
        .call_tool(
            "session_inbox",
            "session_inbox",
            json!({"project_id": project_id}),
        )
        .await;
    steps.push(s2);
    let (ctx, s3) = worker
        .call_tool(
            "task_context_full",
            "task_context",
            json!({
                "project_id": project_id,
                "task_id": active_task_id,
                "detail_level": "full",
            }),
        )
        .await;
    steps.push(s3);
    ctx["task"]["revision"].as_i64().expect("active task rev")
}

async fn takeover_and_checkpoint(
    worker: &mut AgentClient,
    project_id: &str,
    active_task_id: &str,
    rev: i64,
    steps: &mut Vec<super::metrics::StepSample>,
) {
    let (taken, s4) = worker
        .call_tool(
            "work_takeover",
            "work_takeover",
            json!({
                "project_id": project_id,
                "task_id": active_task_id,
                "expected_revision": rev,
                "reason": "Synthetic resumed session recovering claim after lost token.",
            }),
        )
        .await;
    steps.push(s4);
    let attempt = &taken["data"];
    let (_, s5) = worker
        .call_tool(
            "work_checkpoint",
            "work_checkpoint",
            json!({
                "project_id": project_id,
                "attempt_id": attempt["id"],
                "claim_token": attempt["claim_token"],
                "expected_revision": attempt["revision"],
                "progress": "Synthetic post-resume worker checkpoint.",
            }),
        )
        .await;
    steps.push(s5);
}

pub(super) async fn run_pickup_clean(
    worker: &mut AgentClient,
    project_id: &str,
    target_task_id: &str,
) -> (ClaimState, String, WorkflowRun) {
    let mut steps = Vec::new();
    let server_version = scan_board_for_pickup(worker, project_id, &mut steps).await;
    let state = claim_ready_ticket(worker, project_id, target_task_id, &mut steps).await;
    let run = WorkflowRun {
        id: "pickup_clean".to_owned(),
        group: "pickup".to_owned(),
        primary_role: "worker".to_owned(),
        steps,
    };
    (state, server_version, run)
}

async fn scan_board_for_pickup(
    worker: &mut AgentClient,
    project_id: &str,
    steps: &mut Vec<super::metrics::StepSample>,
) -> String {
    let (info, s1) = worker
        .call_tool("service_info", "service_info", json!({}))
        .await;
    steps.push(s1);
    let (_, s2) = worker
        .call_tool("project_list", "project_list", json!({}))
        .await;
    steps.push(s2);
    let (_, s3) = worker
        .call_tool(
            "session_inbox",
            "session_inbox",
            json!({"project_id": project_id}),
        )
        .await;
    steps.push(s3);
    let (_, s4) = worker
        .call_tool("task_list", "task_list", json!({"project_id": project_id}))
        .await;
    steps.push(s4);
    info["version"].as_str().unwrap_or("0.1.0").to_owned()
}

async fn claim_ready_ticket(
    worker: &mut AgentClient,
    project_id: &str,
    target_task_id: &str,
    steps: &mut Vec<super::metrics::StepSample>,
) -> ClaimState {
    let (ctx, s5) = worker
        .call_tool(
            "task_context_summary",
            "task_context",
            json!({
                "project_id": project_id,
                "task_id": target_task_id,
                "detail_level": "summary",
            }),
        )
        .await;
    steps.push(s5);
    let (claimed, s6) = worker
        .call_tool(
            "work_claim",
            "work_claim",
            json!({
                "project_id": project_id,
                "task_id": target_task_id,
                "expected_revision": ctx["task"]["revision"],
                "direction_cursor": ctx["direction_cursor"],
            }),
        )
        .await;
    steps.push(s6);
    let data = &claimed["data"];
    assert_eq!(data["task"]["status_category"], "active");
    ClaimState {
        task_id: target_task_id.to_owned(),
        attempt_id: data["id"].as_str().expect("attempt id").to_owned(),
        attempt_revision: data["revision"].as_i64().expect("attempt rev"),
        claim_token: data["claim_token"]
            .as_str()
            .expect("claim token")
            .to_owned(),
        acceptance_revision: ctx["task"]["acceptance_revision"]
            .as_i64()
            .expect("acceptance rev"),
    }
}

pub(super) async fn run_pickup_conflict_retry(
    worker: &mut AgentClient,
    project_id: &str,
    target_task_id: &str,
) -> WorkflowRun {
    let mut steps = Vec::new();
    let (_, s1) = worker
        .call_tool_expect_error(
            "work_claim_stale_conflict",
            "work_claim",
            json!({
                "project_id": project_id,
                "task_id": target_task_id,
                "expected_revision": 0,
            }),
            "REVISION_CONFLICT",
        )
        .await;
    steps.push(s1);
    let (ctx, s2) = worker
        .call_tool(
            "task_context_refresh",
            "task_context",
            json!({
                "project_id": project_id,
                "task_id": target_task_id,
                "detail_level": "summary",
            }),
        )
        .await;
    steps.push(s2);
    let (claimed, s3) = worker
        .call_tool(
            "work_claim_retry",
            "work_claim",
            json!({
                "project_id": project_id,
                "task_id": target_task_id,
                "expected_revision": ctx["task"]["revision"],
                "direction_cursor": ctx["direction_cursor"],
            }),
        )
        .await;
    assert_eq!(claimed["data"]["task"]["status_category"], "active");
    steps.push(s3);
    WorkflowRun {
        id: "pickup_conflict_retry".to_owned(),
        group: "pickup".to_owned(),
        primary_role: "worker".to_owned(),
        steps,
    }
}

pub(super) async fn run_submission(
    worker: &mut AgentClient,
    project_id: &str,
    claim: &ClaimState,
) -> (SubmittedState, WorkflowRun) {
    let mut steps = Vec::new();
    let ctx = checkpoint_and_refresh(worker, project_id, claim, &mut steps).await;
    let (att_id, sha) =
        upload_and_attach_report(worker, project_id, &claim.task_id, &mut steps).await;
    let (submitted, s5) = submit_work_call(worker, project_id, claim, &ctx, (&att_id, &sha)).await;
    steps.push(s5);
    let run = WorkflowRun {
        id: "submission".to_owned(),
        group: "submission".to_owned(),
        primary_role: "worker".to_owned(),
        steps,
    };
    (submitted, run)
}

async fn checkpoint_and_refresh(
    worker: &mut AgentClient,
    project_id: &str,
    claim: &ClaimState,
    steps: &mut Vec<StepSample>,
) -> Value {
    let (_, s1) = worker
        .call_tool(
            "work_checkpoint",
            "work_checkpoint",
            json!({
                "project_id": project_id, "attempt_id": claim.attempt_id,
                "claim_token": claim.claim_token, "expected_revision": claim.attempt_revision,
                "progress": "Synthetic implementation complete; staging submission report.",
            }),
        )
        .await;
    steps.push(s1);
    let (ctx, s2) = worker
        .call_tool(
            "task_context_summary",
            "task_context",
            json!({
                "project_id": project_id, "task_id": claim.task_id, "detail_level": "summary",
            }),
        )
        .await;
    steps.push(s2);
    ctx
}

async fn upload_and_attach_report(
    worker: &mut AgentClient,
    project_id: &str,
    task_id: &str,
    steps: &mut Vec<StepSample>,
) -> (String, String) {
    let (upload_id, sha, s3) = worker
        .stage_upload(
            "stage_report_upload",
            project_id,
            task_id,
            "synthetic-report.txt",
            WORKFLOW_ATTACHMENT_TEXT.as_bytes(),
        )
        .await;
    steps.push(s3);
    let (att, s4) = worker
        .call_tool(
            "attachment_add",
            "attachment_add",
            json!({
                "project_id": project_id, "task_id": task_id,
                "staged_upload": upload_id, "name": "synthetic-report.txt",
                "mode": "managed", "expected_sha256": sha,
            }),
        )
        .await;
    steps.push(s4);
    let att_id = att["data"]["id"]
        .as_str()
        .expect("attachment id")
        .to_owned();
    (att_id, sha)
}

async fn submit_work_call(
    worker: &mut AgentClient,
    project_id: &str,
    claim: &ClaimState,
    ctx: &Value,
    (att_id, sha): (&str, &str),
) -> (SubmittedState, super::metrics::StepSample) {
    let (res, sample) = worker
        .call_tool(
            "work_submit",
            "work_submit",
            json!({
                "project_id": project_id,
                "attempt_id": claim.attempt_id,
                "claim_token": claim.claim_token,
                "expected_revision": ctx["task"]["revision"],
                "acceptance_revision": claim.acceptance_revision,
                "direction_cursor": ctx["direction_cursor"],
                "evidence_manifest": {
                    "kind": "artifact",
                    "artifact_refs": [{"artifact_id": att_id, "sha256": sha}],
                    "checks": [{"name": "synthetic_suite", "result": "passed"}],
                },
                "acceptance_evidence": acceptance_evidence_rows(att_id, sha, "synthetic_suite"),
                "final_report": "Synthetic submission report for baseline measurement.",
            }),
        )
        .await;
    let data = &res["data"];
    assert_eq!(data["task"]["status_category"], "review");
    let state = SubmittedState {
        task_id: claim.task_id.clone(),
        review_request_id: data["review_request_ids"][0]
            .as_str()
            .expect("review request id")
            .to_owned(),
        manifest_id: data["manifest_id"]
            .as_str()
            .expect("manifest id")
            .to_owned(),
    };
    (state, sample)
}
