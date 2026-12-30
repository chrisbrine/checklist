use super::client::AgentClient;
use serde_json::{Value, json};

const SEED_ATTACHMENT_BODY: &[u8] =
    b"Synthetic seeded submission report artifact for disposable benchmark board.\n";
const SEED_REVIEW_BODY: &str =
    "Synthetic seeded independent review report confirming acceptance checks passed.";

pub(super) async fn seed_call(client: &mut AgentClient, tool: &str, args: Value) -> Value {
    client.call_tool("seed", tool, args).await.0
}

pub(super) async fn claim_ticket(
    worker: &mut AgentClient,
    project_id: &str,
    task_id: &str,
) -> (Value, i64) {
    let ctx = seed_call(
        worker,
        "task_context",
        json!({"project_id": project_id, "task_id": task_id}),
    )
    .await;
    let acc_rev = ctx["task"]["acceptance_revision"]
        .as_i64()
        .expect("acc rev");
    let claimed = seed_call(
        worker,
        "work_claim",
        json!({
            "project_id": project_id, "task_id": task_id,
            "expected_revision": ctx["task"]["revision"],
            "direction_cursor": ctx["direction_cursor"],
        }),
    )
    .await;
    (claimed["data"].clone(), acc_rev)
}

pub(super) async fn submit_seeded_ticket(
    worker: &mut AgentClient,
    project_id: &str,
    task_id: &str,
) -> Value {
    let (claim, acc_rev) = claim_ticket(worker, project_id, task_id).await;
    let (upload_id, sha, _) = worker
        .stage_upload(
            "seed",
            project_id,
            task_id,
            "seeded-report.txt",
            SEED_ATTACHMENT_BODY,
        )
        .await;
    let att = seed_call(
        worker,
        "attachment_add",
        json!({
            "project_id": project_id, "task_id": task_id, "staged_upload": upload_id,
            "name": "seeded-report.txt", "mode": "managed", "expected_sha256": sha,
        }),
    )
    .await;
    let att_id = att["data"]["id"].as_str().expect("att id").to_owned();
    let ctx = seed_call(
        worker,
        "task_context",
        json!({"project_id": project_id, "task_id": task_id}),
    )
    .await;
    let submitted = seed_call(
        worker,
        "work_submit",
        json!({
            "project_id": project_id, "attempt_id": claim["id"],
            "claim_token": claim["claim_token"], "expected_revision": ctx["task"]["revision"],
            "acceptance_revision": acc_rev, "direction_cursor": ctx["direction_cursor"],
            "evidence_manifest": {
                "kind": "artifact", "artifact_refs": [{"artifact_id": att_id, "sha256": sha}],
                "checks": [{"name": "seeded_check", "result": "passed"}],
            },
            "acceptance_evidence": acceptance_evidence_rows(&att_id, &sha, "seeded_check"),
            "final_report": "Synthetic seeded submission report.",
        }),
    )
    .await;
    submitted["data"].clone()
}

pub(super) async fn pass_seeded_review(
    reviewer: &mut AgentClient,
    project_id: &str,
    task_id: &str,
    submitted: &Value,
) {
    let req_id = submitted["review_request_ids"][0].as_str().expect("req id");
    let manifest_id = submitted["manifest_id"].as_str().expect("manifest id");
    let tctx = seed_call(
        reviewer,
        "task_context",
        json!({"project_id": project_id, "task_id": task_id}),
    )
    .await;
    let claim = seed_call(
        reviewer,
        "work_claim",
        json!({
            "project_id": project_id, "task_id": task_id,
            "expected_revision": tctx["task"]["revision"], "phase": "review",
            "review_request_id": req_id, "target_manifest_id": manifest_id,
            "gate": "review", "direction_cursor": tctx["direction_cursor"],
        }),
    )
    .await["data"]
        .clone();
    let post = seed_call(
        reviewer,
        "task_context",
        json!({"project_id": project_id, "task_id": task_id}),
    )
    .await;
    let rctx = seed_call(
        reviewer,
        "review_context",
        json!({
            "project_id": project_id, "task_id": task_id,
            "review_request_id": req_id, "target_manifest_id": manifest_id, "gate": "review",
        }),
    )
    .await;
    record_seeded_pass(
        reviewer,
        project_id,
        (req_id, manifest_id, &post["direction_cursor"]),
        &claim,
        &rctx,
    )
    .await;
}

async fn record_seeded_pass(
    reviewer: &mut AgentClient,
    project_id: &str,
    (req_id, manifest_id, cursor): (&str, &str, &Value),
    claim: &Value,
    rctx: &Value,
) {
    let ev = seed_call(
        reviewer,
        "review_evidence_add",
        json!({
            "project_id": project_id, "attempt_id": claim["id"],
            "claim_token": claim["claim_token"],
            "title": "Synthetic seeded review report", "body": SEED_REVIEW_BODY,
        }),
    )
    .await;
    let ev_ref = json!({"artifact_id": ev["data"]["id"], "sha256": ev["data"]["sha256"]});
    let assessment = build_pass_assessment(&rctx["review_contract"], manifest_id, &ev_ref);
    let recorded = seed_call(
        reviewer,
        "review_record",
        json!({
            "project_id": project_id, "attempt_id": claim["id"],
            "claim_token": claim["claim_token"], "review_request_id": req_id,
            "target_manifest_id": manifest_id, "gate": "review",
            "direction_cursor": cursor, "verdict": "pass", "checks": [],
            "review_assessment": assessment,
        }),
    )
    .await;
    assert_eq!(recorded["data"]["verdict"], "pass");
    assert_eq!(recorded["data"]["completion"]["completed"], true);
}

pub(super) fn acceptance_evidence_rows(att_id: &str, sha: &str, check: &str) -> Value {
    let rows = (0..3)
        .map(|item| {
            json!({
                "item": item,
                "evidence_refs": [
                    {"kind": "attachment", "attachment_id": att_id, "sha256": sha},
                    {"kind": "check", "name": check}
                ]
            })
        })
        .collect();
    Value::Array(rows)
}

pub(super) fn build_pass_assessment(
    contract: &Value,
    manifest_id: &str,
    evidence_ref: &Value,
) -> Value {
    let map_reqs = |key: &str| -> Vec<Value> {
        contract[key]
            .as_array()
            .expect("review contract array")
            .iter()
            .map(|row| {
                json!({
                    "requirement_id": row["id"], "result": "pass",
                    "rationale": "Synthetic verification confirmed requirement.",
                    "evidence_refs": [evidence_ref],
                })
            })
            .collect()
    };
    json!({
        "contract_sha256": contract["sha256"], "target_manifest_id": manifest_id,
        "acceptance": map_reqs("acceptance"),
        "project_requirements": map_reqs("project_requirements"),
        "evidence_refs": [evidence_ref],
        "instruction_coverage": contract["project_instruction_refs"],
        "all_applicable_project_requirements_assessed": true,
        "additional_requirements": [],
    })
}
