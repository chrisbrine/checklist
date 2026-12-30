//! Live PG 19 + HTTPS MCP/HTTP authorization regressions for CL-806:
//! 1. Formal reviewer `attachment_list` parity whenever `attachment_read` is authorized.
//! 2. Multi-review sequence: finishing review #1 and opening queued review #2 in the same
//!    reviewer session, plus HEIR-912 post-claim `review_context` and `history_list`.

use super::env::{Cl806Env, SubmittedTarget};
use crate::suite_pass40_cl806::identity_fixture::{OTHER_PROJECT, PROJECT};
use checklist_client::commands::mcp::Mcp;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(crate) async fn verify_attachment_list_parity(env: &Cl806Env) {
    let mut impl_mcp = env.mcp(&env.implementer);
    let task_id = env
        .create_ready_ticket("CL806-1", "Attachment list parity")
        .await;
    let (att_id, att_sha) = env
        .attach_text(&mut impl_mcp, &task_id, "evidence.txt", "managed-bytes\n")
        .await;

    let mut reader_mcp = env.mcp(&env.attachment_reader);
    assert_reader_tool_visibility(env, &mut reader_mcp).await;
    assert_reader_reads_and_lists(env, &mut reader_mcp, &task_id, &att_id, &att_sha).await;
    assert_reader_other_project_denied(env, &mut reader_mcp, &task_id).await;
}

async fn assert_reader_tool_visibility(env: &Cl806Env, reader_mcp: &mut Mcp) {
    let tools = env.list_tools(reader_mcp).await;
    for expected in [
        "attachment_list",
        "attachment_read",
        "attachment_read_release",
    ] {
        assert!(
            tools.contains(expected),
            "attachment_read reviewer missing {expected}"
        );
    }
    assert!(!tools.contains("backup_create"));
    assert!(!tools.contains("attachment_cleanup_preview"));
}

async fn assert_reader_reads_and_lists(
    env: &Cl806Env,
    reader_mcp: &mut Mcp,
    task_id: &str,
    att_id: &str,
    att_sha: &str,
) {
    let meta = env
        .ok(
            reader_mcp,
            "attachment_read",
            json!({"project_id": PROJECT, "attachment_id": att_id, "representation": "metadata"}),
        )
        .await;
    assert_eq!(meta["data"]["sha256"], att_sha, "{meta}");

    let listed = env
        .ok(
            reader_mcp,
            "attachment_list",
            json!({"project_id": PROJECT, "task_id": task_id}),
        )
        .await;
    assert_eq!(listed["total"], 1, "{listed}");
    assert_eq!(listed["attachments"][0]["id"], att_id, "{listed}");

    let (status, http_list) = env
        .http_get(
            &env.attachment_reader,
            &format!("/v1/projects/{PROJECT}/tickets/{task_id}/attachments"),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{http_list}");
    assert_eq!(http_list["data"]["attachments"][0]["id"], att_id);
}

async fn assert_reader_other_project_denied(env: &Cl806Env, reader_mcp: &mut Mcp, task_id: &str) {
    let denied = env
        .err(
            reader_mcp,
            "attachment_list",
            json!({"project_id": OTHER_PROJECT, "task_id": task_id}),
        )
        .await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN", "{denied}");

    let (other_status, _) = env
        .http_get(
            &env.attachment_reader,
            &format!("/v1/projects/{OTHER_PROJECT}/tickets/{task_id}/attachments"),
        )
        .await;
    assert_eq!(other_status, StatusCode::FORBIDDEN);
}

pub(crate) async fn verify_multi_review_and_post_claim_context(env: &Cl806Env) {
    let mut impl_mcp = env.mcp(&env.implementer);
    let task_one = env
        .create_ready_ticket("CL806-2", "First queued review")
        .await;
    let task_two = env
        .create_ready_ticket("CL806-3", "Second queued review")
        .await;
    let target_one = env
        .submit_ticket(&mut impl_mcp, &task_one, "first.txt", "first-proof\n")
        .await;
    let target_two = env
        .submit_ticket(&mut impl_mcp, &task_two, "second.txt", "second-proof\n")
        .await;

    let mut rev_mcp = env.mcp(&env.reviewer);
    complete_single_review(env, &mut rev_mcp, &target_one, "First review report").await;

    // Immediately open a second queued review_context in the SAME formal reviewer session.
    let second_pre = env
        .ok(&mut rev_mcp, "review_context", target_two.context_args())
        .await;
    assert_eq!(second_pre["review_request"]["state"], "queued");
    assert_eq!(second_pre["target_manifest"]["id"], target_two.manifest_id);

    let (http_status, http_ctx) = env
        .http_get(
            &env.reviewer,
            &format!(
                "/v1/projects/{PROJECT}/review-requests/{}/context?task_id={}&target_manifest_id={}&gate=review",
                target_two.request_id, target_two.task_id, target_two.manifest_id
            ),
        )
        .await;
    assert_eq!(http_status, StatusCode::OK, "{http_ctx}");
    assert_eq!(http_ctx["data"]["review_request"]["state"], "queued");

    complete_single_review(env, &mut rev_mcp, &target_two, "Second review report").await;
}

async fn complete_single_review(
    env: &Cl806Env,
    rev_mcp: &mut Mcp,
    target: &SubmittedTarget,
    report_title: &str,
) {
    let claim = env.claim_review(rev_mcp, target).await;
    assert_eq!(claim.post_ctx["review_request"]["state"], "active");
    let cursor = claim.post_ctx["direction_cursor"]
        .as_str()
        .unwrap()
        .to_owned();
    let contract = &claim.post_ctx["review_contract"];

    // HEIR-912 regression: post-claim attachment_list and history_list succeed in reviewer session.
    let listed = env
        .ok(
            rev_mcp,
            "attachment_list",
            json!({"project_id": PROJECT, "task_id": target.task_id}),
        )
        .await;
    assert!(listed["total"].as_i64().unwrap_or(0) >= 1, "{listed}");
    let history = env
        .ok(
            rev_mcp,
            "history_list",
            json!({"project_id": PROJECT, "task_id": target.task_id}),
        )
        .await;
    assert!(history["events"].is_array(), "{history}");

    let body = format!("Verified target {}", target.manifest_id);
    let (report_id, report_sha) = env.add_report(rev_mcp, &claim, report_title, &body).await;
    let assessment = pass_assessment(target, contract, &report_id, &report_sha);
    let recorded = env
        .ok(
            rev_mcp,
            "review_record",
            json!({
                "project_id": PROJECT,
                "attempt_id": claim.attempt_id,
                "claim_token": claim.claim_token,
                "review_request_id": target.request_id,
                "target_manifest_id": target.manifest_id,
                "gate": "review",
                "direction_cursor": cursor,
                "verdict": "pass",
                "review_assessment": assessment,
            }),
        )
        .await;
    assert_eq!(recorded["data"]["verdict"], "pass", "{recorded}");
}

fn pass_assessment(
    target: &SubmittedTarget,
    contract: &Value,
    report_id: &str,
    report_sha: &str,
) -> Value {
    let refs = json!([
        {"artifact_id": report_id, "sha256": report_sha},
        {"artifact_id": target.artifact_id, "sha256": target.artifact_sha},
    ]);
    let map_items = |rows: &Value| -> Vec<Value> {
        rows.as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                json!({
                    "requirement_id": row["id"],
                    "result": "pass",
                    "rationale": "Verified submitted artifact and independent checks.",
                    "evidence_refs": refs,
                })
            })
            .collect()
    };
    json!({
        "target_manifest_id": target.manifest_id,
        "contract_sha256": contract["sha256"],
        "acceptance": map_items(&contract["acceptance"]),
        "project_requirements": map_items(&contract["project_requirements"]),
        "evidence_refs": refs,
        "instruction_coverage": contract["project_instruction_refs"],
        "all_applicable_project_requirements_assessed": true,
        "additional_requirements": [],
    })
}
