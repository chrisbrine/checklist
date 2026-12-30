//! CL-647 (structured message semantics & non-authority) and CL-649 (expected responses).

use super::harness::{Pass32Env, TASK_A1, TASK_A2, TRIAGE_A};
use crate::suite_pass32::identity_fixture::PROJECT;
use checklist_client::commands::mcp::Mcp;
use serde_json::json;

#[path = "merged_roles.rs"]
mod merged_roles;

const PURPOSES: &[&str] = &[
    "status_update",
    "question",
    "blocker",
    "handoff",
    "dependency_ready",
    "review_ready",
    "decision",
    "action_required",
];

#[checklist_test_pg::pg_test]
async fn structured_semantics_render_consistently_and_agent_notes_never_grant_authority() {
    let env = Pass32Env::new().await;
    let mut mcp_a = env.mcp(&env.worker_a);
    let mut mcp_b = env.mcp(&env.worker_b);
    env.claim_ticket(&mut mcp_a, PROJECT, TASK_A1).await;

    for purpose in PURPOSES {
        assert_purpose_write(&env, &mut mcp_b, purpose).await;
    }
    assert_ticket_and_triage_projections(&env, &mut mcp_a, &mut mcp_b).await;
}

async fn assert_purpose_write(env: &Pass32Env, mcp_b: &mut Mcp, purpose: &str) {
    let sent = env
        .ok(
            mcp_b,
            "message_send",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_A1,
                "body": format!("Note with purpose {purpose}"),
                "purpose": purpose,
                "action_requested": format!("Review {purpose}"),
                "related_task_ids": ["SHARED-2"],
                "evidence_refs": [{"kind": "report", "id": "rep-1", "name": "check.log"}],
            }),
        )
        .await;
    let data = &sent["data"];
    assert_eq!(data["purpose"], purpose);
    assert_eq!(data["action_requested"], format!("Review {purpose}"));
    assert_eq!(data["related_tickets"][0]["task_id"], TASK_A2);
    assert_eq!(data["related_tickets"][0]["key"], "SHARED-2");
    assert_eq!(data["evidence_refs"][0]["kind"], "report");
    assert!(
        data["text_fallback"]
            .as_str()
            .unwrap()
            .contains("Action requested:")
    );
    assert_eq!(data["grants_authority"], false);
    assert_eq!(data["requires_action"], false);
    assert_eq!(data["provenance"]["grants_authority"], false);
    assert_eq!(data["provenance"]["origin"], "agent");
}

async fn assert_ticket_and_triage_projections(env: &Pass32Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp) {
    let history = env
        .ok(
            mcp_a,
            "history_list",
            json!({"project_id": PROJECT, "task_id": TASK_A1}),
        )
        .await;
    assert!(
        history["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| { m["purpose"] == "decision" && m["action_requested"] == "Review decision" }),
        "decision purpose missing in history_list: {history}"
    );
    let ctx = env
        .ok(
            mcp_a,
            "task_context",
            json!({"project_id": PROJECT, "task_id": TASK_A1}),
        )
        .await;
    assert!(
        ctx["recent_messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| { m["purpose"] == "action_required" && m["grants_authority"] == false }),
        "purpose missing in task_context: {ctx}"
    );
    let triage_sent = env
        .ok(
            mcp_b,
            "message_send",
            json!({
                "project_id": PROJECT, "triage_id": TRIAGE_A,
                "body": "Triage blocker update", "purpose": "blocker",
                "action_requested": "Reassign work",
            }),
        )
        .await;
    assert_eq!(triage_sent["data"]["purpose"], "blocker");
    let triage_history = env
        .ok(
            mcp_a,
            "history_list",
            json!({"project_id": PROJECT, "triage_id": TRIAGE_A}),
        )
        .await;
    assert!(
        triage_history["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| { m["purpose"] == "blocker" && m["action_requested"] == "Reassign work" })
    );
}

#[checklist_test_pg::pg_test]
async fn expected_replies_track_multi_recipient_handoffs_and_stay_separate_from_ack() {
    let env = Pass32Env::new().await;
    let (mut mcp_a, mut mcp_b, mut mcp_c) = env.mcps();

    let (attempt_a, token_a) = setup_triage_and_claim(&env, &mut mcp_a, &mut mcp_b).await;
    let (ask_id, del_a, other_id) = send_two_expected_questions(&env, &mut mcp_c).await;
    assert_ack_does_not_satisfy_and_loop_refused(&env, &mut mcp_a, &mut mcp_c, &ask_id, &del_a)
        .await;
    assert_multi_recipient_and_withdraw(
        &env,
        &mut mcp_a,
        &mut mcp_b,
        &mut mcp_c,
        (&ask_id, &other_id),
    )
    .await;
    assert_handoff_role_reply(
        &env,
        &mut mcp_a,
        &mut mcp_b,
        &mut mcp_c,
        (&attempt_a, &token_a),
    )
    .await;
}

async fn setup_triage_and_claim(
    env: &Pass32Env,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
) -> (String, String) {
    env.ok(
        mcp_b,
        "triage_orchestrate",
        json!({"project_id": PROJECT, "triage_id": TRIAGE_A, "action": "start", "expected_revision": 1}),
    )
    .await;
    env.ok(
        mcp_b,
        "group_membership",
        json!({"project_id": PROJECT, "kind": "triage", "group_id": TRIAGE_A, "action": "add", "task_id": TASK_A1, "expected_revision": 2}),
    )
    .await;
    env.claim_ticket(mcp_a, PROJECT, TASK_A1).await
}

async fn send_two_expected_questions(env: &Pass32Env, mcp_c: &mut Mcp) -> (String, String, String) {
    let ask = env
        .ok(
            mcp_c,
            "message_send",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_A1,
                "body": "Do both holder and coordinator approve this plan?",
                "purpose": "question",
                "expects_reply": true,
            }),
        )
        .await;
    assert_eq!(ask["data"]["expected_response"]["state"], "pending");
    assert_eq!(ask["data"]["expected_response"]["required_count"], 2);
    assert_eq!(
        ask["data"]["expected_response"]["acknowledgment_satisfies"],
        false
    );
    let ask_id = ask["data"]["id"].as_str().unwrap().to_owned();
    let del_a = ask["data"]["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["recipient_session_id"] == env.worker_a.issuer_id)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let other = env
        .ok(
            mcp_c,
            "message_send",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_A1,
                "body": "Second independent question",
                "expects_reply": true,
            }),
        )
        .await;
    (
        ask_id,
        del_a,
        other["data"]["id"].as_str().unwrap().to_owned(),
    )
}

async fn assert_ack_does_not_satisfy_and_loop_refused(
    env: &Pass32Env,
    mcp_a: &mut Mcp,
    mcp_c: &mut Mcp,
    ask_id: &str,
    del_a: &str,
) {
    env.ok(
        mcp_a,
        "message_ack",
        json!({"project_id": PROJECT, "delivery_id": del_a, "reaction": "looking"}),
    )
    .await;
    let sender_work = env
        .ok(mcp_c, "my_work", json!({"project_id": PROJECT}))
        .await;
    assert_eq!(sender_work["counts"]["outstanding_replies"], 2);
    let recipient_work = env
        .ok(mcp_a, "my_work", json!({"project_id": PROJECT}))
        .await;
    assert!(
        recipient_work["attention"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["kind"] == "expected_reply" && item["message_id"] == ask_id),
        "acknowledged expects_reply must remain in recipient my_work.attention: {recipient_work}"
    );
    let loop_err = env
        .err(
            mcp_a,
            "message_send",
            json!({
                "project_id": PROJECT,
                "task_id": TASK_A1,
                "reply_to": ask_id,
                "body": "Trying to bounce expects_reply back",
                "expects_reply": true,
            }),
        )
        .await;
    assert_eq!(loop_err["error"]["code"], "FORBIDDEN", "{loop_err}");
}

async fn assert_multi_recipient_and_withdraw(
    env: &Pass32Env, mcp_a: &mut Mcp, mcp_b: &mut Mcp, mcp_c: &mut Mcp, (ask_id, other_id): (&str, &str),
) {
    env.ok(mcp_a, "message_send", json!({"project_id": PROJECT, "task_id": TASK_A1, "reply_to": ask_id, "body": "Holder agrees."})).await;
    env.ok(mcp_b, "message_send", json!({"project_id": PROJECT, "task_id": TASK_A1, "reply_to": ask_id, "body": "Orchestrator agrees."})).await;
    let after_answers = env.ok(mcp_c, "my_work", json!({"project_id": PROJECT})).await;
    assert_eq!(after_answers["counts"]["outstanding_replies"], 1);
    assert_eq!(after_answers["outstanding_replies"][0]["message_id"], other_id);
    let bad_withdraw = env.err(
        mcp_a,
        "message_send",
        json!({"project_id": PROJECT, "task_id": TASK_A1, "reply_to": other_id, "expected_reply_action": "withdraw", "body": "Unauthorized withdraw"}),
    ).await;
    assert_eq!(bad_withdraw["error"]["code"], "FORBIDDEN");
    env.ok(
        mcp_c,
        "message_send",
        json!({"project_id": PROJECT, "task_id": TASK_A1, "reply_to": other_id, "expected_reply_action": "withdraw", "body": "No longer needed"}),
    ).await;
    assert_eq!(env.ok(mcp_c, "my_work", json!({"project_id": PROJECT})).await["counts"]["outstanding_replies"], 0);
    // Late reply after withdraw records context without reopening the withdrawn expectation.
    env.ok(mcp_a, "message_send", json!({"project_id": PROJECT, "task_id": TASK_A1, "reply_to": other_id, "body": "Late context"})).await;
    assert_eq!(env.ok(mcp_c, "my_work", json!({"project_id": PROJECT})).await["counts"]["outstanding_replies"], 0);
}

async fn assert_handoff_role_reply(
    env: &Pass32Env,
    mcp_a: &mut Mcp,
    mcp_b: &mut Mcp,
    mcp_c: &mut Mcp,
    (attempt_a, token_a): (&str, &str),
) {
    // Non-responsible orchestrator (mcp_b) must not be flagged as owing a handler-only reply.
    let ask = env
        .ok(
            mcp_c,
            "message_send",
            json!({
                "project_id": PROJECT, "task_id": TASK_A1,
                "body": "Handler please confirm after handoff.",
                "expects_reply": true,
                "expected_reply_from": {"kind": "role", "role": "handler"},
            }),
        )
        .await;
    let handoff_msg_id = ask["data"]["id"].as_str().unwrap();
    let orch_inbox = env
        .ok(mcp_b, "session_inbox", json!({"project_id": PROJECT, "task_id": TASK_A1, "view": "actionable"}))
        .await;
    let orch_item = orch_inbox["items"].as_array().unwrap().iter().find(|i| i["message_id"] == handoff_msg_id).unwrap();
    assert!(!orch_item["action_reasons"].as_array().unwrap().iter().any(|r| r == "expects_reply"), "{orch_item}");
    // Single-recipient agent ticket expects_reply (audience=holder) allows holder reply without FORBIDDEN.
    let single = env
        .ok(
            mcp_c,
            "message_send",
            json!({"project_id": PROJECT, "task_id": TASK_A1, "audience": "holder", "body": "Single holder ping", "expects_reply": true}),
        )
        .await;
    env.ok(
        mcp_a,
        "message_send",
        json!({"project_id": PROJECT, "task_id": TASK_A1, "reply_to": single["data"]["id"], "body": "Single holder reply"}),
    )
    .await;
    let offer = env
        .ok(
            mcp_a,
            "work_handoff_offer",
            json!({
                "project_id": PROJECT, "attempt_id": attempt_a, "claim_token": token_a,
                "target_session_id": env.worker_b.issuer_id, "summary": "Handing off ticket",
            }),
        )
        .await;
    env.ok(mcp_b, "work_handoff_accept", json!({"project_id": PROJECT, "offer_id": offer["data"]["id"]})).await;
    env.ok(
        mcp_b,
        "message_send",
        json!({"project_id": PROJECT, "task_id": TASK_A1, "reply_to": handoff_msg_id, "body": "New holder confirming."}),
    )
    .await;
    let after = env.ok(mcp_c, "my_work", json!({"project_id": PROJECT})).await;
    assert_eq!(after["counts"]["outstanding_replies"], 0);
}
