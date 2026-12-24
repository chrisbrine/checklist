//! Offline contract and secret-hygiene validation for CL-722 (runs without PG 19).

use super::schema::assert_no_secrets;
use checklist_api::base::mcp::recovery::{CallHint, OutcomeSpec, decorate_tool_reply};
use checklist_store_core::{
    agent_actions::LiveAgentActions,
    next_actions::{
        CallerCapabilities, claim_wait_rows, enrich_section, format_attention_delivery,
        format_delivery_row, format_recommended_next_step,
    },
};
use serde_json::{Value, json};

pub(crate) fn run() {
    check_linked_reply_and_delivery();
    check_policy_and_credential_templates();
    check_narrowed_capabilities();
    check_active_review_and_single_role_phases();
    check_recovery_templates();
}

fn check_linked_reply_and_delivery() {
    let caps = CallerCapabilities::default();
    let mut item = json!({
        "kind": "expected_reply", "project_id": "proj-1", "task_id": "task-1",
        "delivery_id": "del-99", "message_id": "msg-99", "responsible_role": "handler",
        "reason": "Unread message expects a linked reply.",
        "read_route": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": "proj-1", "delivery_id": "del-99"}}
    });
    format_attention_delivery(&mut item, false, true, &caps);
    let top = format_recommended_next_step(&item, false);
    assert_eq!(top["next_read"]["tool"], "session_inbox");
    assert_eq!(top["next_action"], top["next_read"]);
    assert_eq!(top["read_route"]["arguments"]["delivery_id"], "del-99");
    assert_eq!(top["action_template"]["tool"], "message_send");
    assert_eq!(top["action_template"]["callable"], false);
    assert_eq!(top["missing_inputs"][0]["field"], "body");

    let mut ord = json!({
        "project_id": "proj-1", "delivery_id": "del-100", "message_id": "msg-100",
        "read_route": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": "proj-1", "delivery_id": "del-100"}}
    });
    format_delivery_row(&mut ord, true, false, &caps);
    assert_eq!(ord["next_action"]["tool"], "session_inbox");
    assert_eq!(ord["action_template"]["tool"], "message_ack");
    assert_eq!(ord["action_template"]["requires_prior_read"], true);
}

fn check_policy_and_credential_templates() {
    let caps = CallerCapabilities::default();
    let mut claims = vec![json!({
        "claim_state": "active_claim", "project_id": "proj-1", "task_id": "task-1",
        "attempt_id": "att-1", "attempt_revision": 2, "pending_policy_revision": 5,
        "waiting_for_resource": "pg-slot"
    })];
    let mut waits = claim_wait_rows(&claims);
    enrich_section("active_claims", &mut claims, &caps);
    enrich_section("waits", &mut waits, &caps);
    let claim_missing: Vec<&str> = claims[0]["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["field"].as_str())
        .collect();
    assert_eq!(
        (
            &claims[0]["next_action"]["tool"],
            &claims[0]["action_template"]["tool"],
            claim_missing,
            &waits[0]["next_action"]["tool"],
            &waits[0]["action_template"]["tool"],
        ),
        (
            &json!("task_context"),
            &json!("work_checkpoint"),
            vec!["claim_token", "progress"],
            &json!("task_context"),
            &json!("work_checkpoint"),
        )
    );
    assert_no_secrets(&claims[0], &["secret-claim-token"]);
    assert_no_secrets(&waits[0], &["secret-claim-token"]);
}

fn check_narrowed_capabilities() {
    let cap_list = json!(["my_work", "triage_list"]);
    let live = LiveAgentActions::from_row(
        "proj-1".into(),
        1,
        "read".into(),
        json!(["worker"]),
        [
            cap_list.clone(),
            cap_list.clone(),
            cap_list.clone(),
            cap_list,
        ],
        None,
    );
    let caps = CallerCapabilities::decode_rows(&CallerCapabilities::encode_live(&[live]));
    let mut coord = vec![json!({
        "project_id": "proj-1", "triage_id": "tr-1", "revision": 4, "recovery_required": true
    })];
    enrich_section("coordination", &mut coord, &caps);
    assert_eq!(coord[0]["next_read"]["tool"], "triage_list");
    assert_eq!(coord[0]["next_action"]["tool"], "triage_list");
    assert!(coord[0]["action_template"].is_null());
}

fn check_active_review_and_single_role_phases() {
    let caps = json!([
        "my_work",
        "task_context",
        "review_context",
        "work_claim",
        "work_takeover",
        "review_record"
    ]);
    let mk = |roles: Value| {
        let live = LiveAgentActions::from_row(
            "proj-1".into(),
            1,
            "write".into(),
            roles,
            [caps.clone(), caps.clone(), caps.clone(), caps.clone()],
            None,
        );
        CallerCapabilities::decode_rows(&CallerCapabilities::encode_live(&[live]))
    };
    let (worker, reviewer) = (mk(json!(["worker"])), mk(json!(["reviewer"])));
    let mut rev = vec![json!({
        "claim_state": "active_review", "project_id": "proj-1", "task_id": "t-r",
        "task_revision": 2, "attempt_id": "att-r", "phase": "review",
        "review_request_id": "req-1", "target_manifest_id": "man-1", "gate": "review"
    })];
    enrich_section("active_reviews", &mut rev, &reviewer);
    let mut elig_rev = vec![json!({
        "claim_state": "unclaimed_review", "project_id": "proj-1", "task_id": "t-r",
        "task_revision": 2, "review_request_id": "req-1", "target_manifest_id": "man-1",
        "gate": "review", "next_action": {"tool": "work_claim", "arguments": {"expected_revision": 2}}
    })];
    enrich_section("eligible_reviews", &mut elig_rev, &worker);
    let mut sugg = vec![json!({
        "claim_state": "unclaimed_suggestion", "project_id": "proj-1", "task_id": "t-i",
        "task_revision": 1, "next_action": {"tool": "work_claim", "arguments": {"expected_revision": 1}}
    })];
    enrich_section("eligible_suggestions", &mut sugg, &reviewer);
    assert_eq!(
        (
            &rev[0]["action_template"]["arguments"]["target_manifest_id"],
            rev[0]["action_template"]["arguments"]
                .get("manifest_id")
                .is_none(),
            elig_rev[0]["action_template"].is_null(),
            sugg[0]["action_template"].is_null(),
        ),
        (&json!("man-1"), true, true, true)
    );
}

fn check_recovery_templates() {
    let secret = "super-secret-claim-token-value";
    let args = json!({"project_id": "proj-1", "attempt_id": "att-1", "claim_token": secret});
    let mut reply = json!({
        "isError": true,
        "content": [{"type": "text", "text": ""}],
        "structuredContent": {
            "error": {"code": "POLICY_ACK_REQUIRED", "details": {"next_tool": "policy_acknowledge", "policy_revision": 3}}
        }
    });
    decorate_tool_reply(
        &mut reply,
        &CallHint {
            tool: "work_submit",
            read_only: false,
            args: &args,
        },
        OutcomeSpec {
            code: "POLICY_ACK_REQUIRED".into(),
            write_outcome: json!("stale_inputs"),
            retryable: true,
            intent_policy: json!("new_intent_after_change"),
        },
    );
    assert_no_secrets(&reply, &[secret]);
    let next: &Value = &reply["structuredContent"]["recovery"]["next_action"];
    let rec_fields: Vec<&str> = next["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["field"].as_str())
        .collect();
    assert_eq!(
        (
            &next["tool"],
            &next["callable"],
            &next["action_template"]["tool"],
            &next["action_template"]["callable"],
            rec_fields,
        ),
        (
            &json!("policy_get"),
            &json!(true),
            &json!("policy_acknowledge"),
            &json!(false),
            vec!["claim_token", "reason"],
        )
    );
}
