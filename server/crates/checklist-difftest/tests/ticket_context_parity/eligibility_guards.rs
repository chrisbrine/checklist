//! End-to-end PostgreSQL 19 verification for held-by-other, pending owner
//! direction, contributor exclusion, independent review/completion, and stale
//! acceptance revisions.

use super::eligibility_harness::{
    EligibilityHarness, assert_empty_actions, assert_role_action, find_action, has_action,
};
use super::eligibility_membership::{SubmittedTarget, claim_and_submit_decision, pass_assessment};
use super::*;
use checklist_domain::identity::encode_secret;
use identity_fixture::sign_command;

#[tokio::test]
async fn held_by_other_and_pending_owner_direction_enforce_live_guards() {
    let h = EligibilityHarness::new().await;
    let task = h.create_ticket("queued", "ready", "Held work").await;
    let claimed = h
        .ok(
            &h.worker_a,
            "work_claim",
            &json!({"project_id":PROJECT,"task_id":task,"expected_revision":1}),
        )
        .await;
    let takeover = verify_holder_and_other_context(&h, &task).await;
    let waive = verify_owner_direction_and_owner_only(&h, &task).await;
    verify_waive_unblocks_submit(&h, &task, &waive).await;
    verify_active_source_execution_blocks_takeover(
        &h,
        &task,
        claimed["id"].as_str().unwrap(),
        &takeover,
    )
    .await;
}

async fn verify_holder_and_other_context(h: &EligibilityHarness, task: &str) -> Value {
    let holder_ctx = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&holder_ctx, "holder", "continue_implementation");
    assert!(has_action(&holder_ctx, "checkpoint_work") && has_action(&holder_ctx, "submit_work"));

    let other_ctx = h.context(&h.worker_b, task, "summary").await;
    assert_role_action(&other_ctx, "holder", "held_by_other_worker");
    assert!(!has_action(&other_ctx, "submit_work") && !has_action(&other_ctx, "claim_work"));
    let mut takeover = find_action(&other_ctx, "takeover_claim")["arguments"].clone();
    takeover["reason"] = json!("Replacing holder");
    takeover
}

async fn verify_owner_direction_and_owner_only(h: &EligibilityHarness, task: &str) -> Value {
    let direction_id = insert_owner_direction(h, task).await;
    let dir_holder = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&dir_holder, "holder", "address_owner_directions");
    assert!(!has_action(&dir_holder, "submit_work") && has_action(&dir_holder, "checkpoint_work"));
    let mut waive = find_action(&dir_holder, "waive_owner_direction")["arguments"].clone();
    assert_eq!(waive["message_id"], direction_id);

    set_agent_rule_changes(h, "owner_only").await;
    let owner_only = h.context(&h.worker_a, task, "summary").await;
    assert!(!has_action(&owner_only, "waive_owner_direction"));
    waive["reason"] = json!("Owner direction superseded");
    assert_eq!(
        h.error_code(&h.worker_a, "direction_waive", &waive).await,
        "FORBIDDEN"
    );
    waive
}

async fn verify_waive_unblocks_submit(h: &EligibilityHarness, task: &str, waive: &Value) {
    set_agent_rule_changes(h, "allowed").await;
    h.ok(&h.worker_a, "direction_waive", waive).await;
    let after_waive = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&after_waive, "holder", "continue_implementation");
    assert!(has_action(&after_waive, "submit_work"));
}

async fn set_agent_rule_changes(h: &EligibilityHarness, mode: &str) {
    sqlx::query("UPDATE checklist.projects SET agent_rule_changes=$2 WHERE id=$1")
        .bind(PROJECT)
        .bind(mode)
        .execute(&h.fixture.pool)
        .await
        .unwrap();
}

async fn verify_active_source_execution_blocks_takeover(
    h: &EligibilityHarness,
    task: &str,
    attempt_id: &str,
    takeover: &Value,
) {
    h.seed_source_execution(task, attempt_id, "running").await;
    let blocked_takeover = h.context(&h.worker_b, task, "summary").await;
    assert!(!has_action(&blocked_takeover, "takeover_claim"));
    assert_eq!(
        h.error_code(&h.worker_b, "work_takeover", takeover).await,
        "SOURCE_EXECUTION_ACTIVE"
    );
}

#[tokio::test]
async fn contributor_exclusion_review_completion_and_stale_revision_match_guards() {
    let h = EligibilityHarness::new().await;
    sqlx::query(
        "UPDATE checklist.projects SET details=details || jsonb_build_object(
            'policy', (details->'policy') || '{\"review_batch_policy\":\"hold_passing_for_batch\"}'::jsonb)
         WHERE id=$1",
    )
    .bind(PROJECT)
    .execute(&h.fixture.pool)
    .await
    .unwrap();
    let task = h
        .create_ticket_kind("queued", "ready", "Review flow", "question")
        .await;
    let submitted = claim_and_submit_decision(&h, &h.worker_a, &task).await;
    verify_contributor_excluded(&h, &task, &submitted).await;
    verify_independent_review_pass(&h, &task, &submitted).await;
    verify_hold_completion_to_done(&h, &task).await;
    verify_stale_acceptance_drops_review_claim(&h).await;
}

async fn verify_contributor_excluded(
    h: &EligibilityHarness,
    task: &str,
    submitted: &SubmittedTarget,
) {
    let contrib = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&contrib, "reviewer", "await_independent_review");
    assert!(!has_action(&contrib, "claim_pending_review"));
    let prep = find_action(&contrib, "prepare_independent_review")["arguments"].clone();
    let prepared = h.ok(&h.worker_a, "review_prepare", &prep).await;
    assert_eq!(prepared["claim_acquired"], false);
    check_mcp_review_revision(h, prep, &prepared["review_request"]["revision"]).await;
    assert_eq!(
        h.error_code(
            &h.worker_a,
            "work_claim",
            &json!({
                "project_id": PROJECT, "task_id": task,
                "expected_revision": contrib["task"]["revision"],
                "phase": "review", "review_request_id": submitted.request_id,
                "target_manifest_id": submitted.manifest_id, "gate": "review",
            }),
        )
        .await,
        "REVIEW_INDEPENDENCE"
    );
}

async fn check_mcp_review_revision(h: &EligibilityHarness, mut args: Value, revision: &Value) {
    let current = revision.as_i64().unwrap();
    args.as_object_mut().unwrap().remove("expected_revision");
    for expected in [None, Some(current), Some(current + 1)] {
        if let Some(value) = expected {
            args["expected_revision"] = json!(value);
        }
        let reply = h.mcp(&h.worker_a, "review_prepare", &args, None).await;
        let data = &reply["structuredContent"];
        if expected.is_some_and(|value| value != current) {
            assert_eq!(data["error"]["code"], "REVISION_CONFLICT", "{reply}");
        } else {
            assert_eq!(data["review_request"]["revision"], current, "{reply}");
            assert_eq!(data["claim_acquired"], false);
        }
    }
}

async fn verify_independent_review_pass(
    h: &EligibilityHarness,
    task: &str,
    submitted: &SubmittedTarget,
) {
    let indep = h.context(&h.worker_b, task, "summary").await;
    assert_role_action(&indep, "reviewer", "claim_pending_review");
    let review_claim_args = find_action(&indep, "claim_pending_review")["arguments"].clone();
    let review_claim = h.ok(&h.worker_b, "work_claim", &review_claim_args).await;

    let post_claim = h.context(&h.worker_b, task, "summary").await;
    assert_role_action(&post_claim, "holder", "review_exact_target");
    let mut record = find_action(&post_claim, "record_review")["arguments"].clone();
    record["claim_token"] = review_claim["claim_token"].clone();
    record["verdict"] = json!("pass");
    record["checks"] = json!([]);
    record["findings"] = json!([]);
    record["finding_resolutions"] = json!([]);
    record["review_assessment"] = pass_assessment(
        h,
        &h.worker_b,
        task,
        submitted,
        review_claim["id"].as_str().unwrap(),
    )
    .await;
    h.ok(&h.worker_b, "review_record", &record).await;
}

async fn verify_hold_completion_to_done(h: &EligibilityHarness, task: &str) {
    let hold_ctx = h.context(&h.worker_a, task, "summary").await;
    assert_role_action(&hold_ctx, "coordinator", "complete_task");
    let complete_args = find_action(&hold_ctx, "complete_task")["arguments"].clone();
    h.ok(&h.worker_a, "task_complete", &complete_args).await;

    let done_ctx = h.context(&h.worker_a, task, "summary").await;
    assert_empty_actions(&done_ctx, "none", "none");
}

async fn verify_stale_acceptance_drops_review_claim(h: &EligibilityHarness) {
    let task = h
        .create_ticket_kind("queued", "ready", "Stale acceptance", "question")
        .await;
    claim_and_submit_decision(h, &h.worker_a, &task).await;
    let before = h.context(&h.worker_b, &task, "summary").await;
    assert_role_action(&before, "reviewer", "claim_pending_review");
    h.ok(
        &h.worker_a,
        "task_edit",
        &json!({
            "project_id": PROJECT, "task_id": task,
            "expected_revision": before["task"]["revision"],
            "patch": {"brief": "Updated acceptance brief"},
        }),
    )
    .await;
    let after = h.context(&h.worker_b, &task, "summary").await;
    assert!(
        !has_action(&after, "claim_pending_review")
            && after["next_action"] != "claim_pending_review"
    );
}

async fn insert_owner_direction(h: &EligibilityHarness, task: &str) -> String {
    let mut args = json!({
        "task_id": task,
        "body": "Follow the updated plan",
        "requires_action": true,
    });
    let signed = sign_command(&h.fixture, "message_send", Some(PROJECT), &args).await;
    let mutation = signed.mutation();
    let challenge = signed.headers.challenge_id.to_string();
    let signature = encode_secret(signed.headers.signature.as_bytes());
    let headers = [
        ("checklist-command-id", mutation.command_id),
        ("checklist-command-admission", mutation.admission.unwrap()),
        ("checklist-device-id", signed.headers.device_id.as_str()),
        ("checklist-challenge-id", challenge.as_str()),
        ("checklist-signature", signature.as_str()),
        ("content-type", "application/json"),
    ];
    args["project_id"] = json!(PROJECT);
    let mut req = h
        .client
        .post(h.url.join("v1/commands/message_send").unwrap())
        .bearer_auth(&h.fixture.owner.access_token);
    for (name, val) in headers {
        req = req.header(name, val);
    }
    let response = req.body(args.to_string()).send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "owner message_send failed: {text}");
    let body: Value = serde_json::from_str(&text).unwrap();
    body["data"]["id"]
        .as_str()
        .expect("direction id")
        .to_owned()
}
