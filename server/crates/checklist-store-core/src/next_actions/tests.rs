//! Unit tests for callable `next_read`, `action_template`, `missing_inputs`,
//! `judgment_needed`, capability filtering, and secret exclusion (CL-722).

#[path = "role_tests.rs"]
mod role_tests;

use super::*;
use crate::agent_actions::LiveAgentActions;
use serde_json::json;

pub(super) fn scoped_caps(permission: &str, roles: &[&str], caps: &[&str]) -> CallerCapabilities {
    let cap_val = json!(caps);
    let live = LiveAgentActions::from_row(
        "p1".into(),
        1,
        permission.into(),
        json!(roles),
        [cap_val.clone(), cap_val.clone(), cap_val.clone(), cap_val],
        None,
    );
    CallerCapabilities::decode_rows(&CallerCapabilities::encode_live(&[live]))
}

#[test]
fn linked_reply_preserves_read_route_and_marks_body_missing() {
    let caps = CallerCapabilities::default();
    let mut reply_item = json!({
        "kind": "expected_reply", "project_id": "p1", "task_id": "t1", "key": "CL-1",
        "title": "Question", "delivery_id": "del-1", "message_id": "msg-1",
        "responsible_role": "handler", "reason": "Unread message expects a linked reply.",
        "read_route": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": "p1", "delivery_id": "del-1"}}
    });
    format_attention_delivery(&mut reply_item, false, true, &caps);
    assert_reply_read_and_template(&reply_item);
    let top = format_recommended_next_step(&reply_item, false);
    assert_eq!(
        (
            &top["read_route"]["tool"],
            &top["read_route"]["arguments"]["delivery_id"],
            &top["next_read"]["tool"],
            &top["next_action"]["tool"],
            &top["action_template"]["tool"],
        ),
        (
            &json!("session_inbox"),
            &json!("del-1"),
            &json!("session_inbox"),
            &json!("session_inbox"),
            &json!("message_send"),
        )
    );
}

fn assert_reply_read_and_template(reply_item: &serde_json::Value) {
    assert_eq!(
        (
            &reply_item["next_read"]["tool"],
            &reply_item["next_read"]["callable"],
            &reply_item["next_read"]["arguments"],
            &reply_item["next_action"],
        ),
        (
            &json!("session_inbox"),
            &json!(true),
            &json!({"project_id": "p1", "delivery_id": "del-1"}),
            &reply_item["next_read"],
        )
    );
    assert_eq!(
        (
            &reply_item["action_template"]["tool"],
            &reply_item["action_template"]["callable"],
            &reply_item["action_template"]["needs_agent_input"],
            &reply_item["action_template"]["requires_prior_read"],
            reply_item["action_template"]["arguments"]
                .get("body")
                .is_none(),
        ),
        (
            &json!("message_send"),
            &json!(false),
            &json!(true),
            &json!(true),
            true
        )
    );
    assert_eq!(
        (
            &reply_item["missing_inputs"][0]["field"],
            &reply_item["missing_inputs"][0]["supplied_by"],
            &reply_item["judgment_needed"]["required"],
            &reply_item["judgment_needed"]["owner_or_agent"],
        ),
        (
            &json!("body"),
            &json!("agent"),
            &json!(true),
            &json!("agent")
        )
    );
}

#[test]
fn unread_ordinary_and_owner_direction_open_before_acknowledgment() {
    let caps = CallerCapabilities::default();
    let mut unread_ordinary = json!({
        "project_id": "p1", "delivery_id": "del-2", "message_id": "msg-2",
        "read_route": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": "p1", "delivery_id": "del-2"}}
    });
    format_delivery_row(&mut unread_ordinary, true, false, &caps);
    assert_eq!(
        (
            &unread_ordinary["next_action"]["tool"],
            &unread_ordinary["action_template"]["tool"],
            &unread_ordinary["action_template"]["requires_prior_read"],
        ),
        (&json!("session_inbox"), &json!("message_ack"), &json!(true))
    );

    let mut dir = json!({
        "kind": "owner_direction", "project_id": "p1", "task_id": "t1", "key": "CL-1",
        "title": "Direction", "delivery_id": "del-dir", "message_id": "msg-dir",
        "responsible_role": "implementer", "reason": "Unread owner direction.",
        "read_route": {"tool": "session_inbox", "kind": "read", "arguments": {"project_id": "p1", "delivery_id": "del-dir"}}
    });
    format_attention_delivery(&mut dir, true, true, &caps);
    let top = format_recommended_next_step(&dir, false);
    assert_eq!(
        (
            &top["next_read"]["tool"],
            &top["next_read"]["arguments"],
            &top["read_route"]["arguments"]["delivery_id"],
            &top["delivery_id"],
            &top["message_id"],
            &top["action_template"]["tool"],
            &top["action_template"]["requires_prior_read"],
        ),
        (
            &json!("session_inbox"),
            &json!({"project_id": "p1", "delivery_id": "del-dir"}),
            &json!("del-dir"),
            &json!("del-dir"),
            &json!("msg-dir"),
            &json!("message_ack"),
            &json!(true),
        )
    );
}

#[test]
fn pending_policy_and_resource_wait_replace_incomplete_checkpoint_with_callable_read() {
    let caps = CallerCapabilities::default();
    let mut claims = vec![json!({
        "claim_state": "active_claim", "project_id": "p1", "task_id": "t1",
        "attempt_id": "att-1", "attempt_revision": 3, "pending_policy_revision": 9
    })];
    enrich_section("active_claims", &mut claims, &caps);
    let item = &claims[0];
    let fields: Vec<&str> = item["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["field"].as_str())
        .collect();
    assert_eq!(
        (
            &item["next_read"]["tool"],
            &item["next_action"]["tool"],
            &item["action_template"]["tool"],
            &item["action_template"]["callable"],
            item["action_template"]["arguments"]
                .get("claim_token")
                .is_none(),
            fields,
            &item["missing_inputs"][0]["supplied_by"],
        ),
        (
            &json!("task_context"),
            &json!("task_context"),
            &json!("work_checkpoint"),
            &json!(false),
            true,
            vec!["claim_token", "progress"],
            &json!("caller_session_state"),
        )
    );

    let mut waits = vec![
        json!({"kind": "resource_wait", "project_id": "p1", "task_id": "t1", "attempt_id": "att-1", "attempt_revision": 3}),
        json!({"kind": "human_request", "project_id": "p1", "task_id": "t1", "request_id": "req-1"}),
    ];
    enrich_section("waits", &mut waits, &caps);
    assert_eq!(
        (
            &waits[0]["next_action"]["tool"],
            &waits[0]["action_template"]["tool"],
            waits[0]["action_template"]["arguments"]
                .get("claim_token")
                .is_none(),
            &waits[1]["judgment_needed"]["owner_or_agent"],
        ),
        (
            &json!("task_context"),
            &json!("work_checkpoint"),
            true,
            &json!("owner")
        )
    );
}

#[test]
fn narrowed_and_readonly_grants_never_suggest_unauthorized_tools() {
    let narrow = scoped_caps(
        "read",
        &["worker"],
        &["my_work", "session_inbox", "triage_list"],
    );
    let mut coord = vec![json!({
        "project_id": "p1", "triage_id": "tr-1", "revision": 4, "recovery_required": true
    })];
    enrich_section("coordination", &mut coord, &narrow);
    assert_eq!(
        (
            &coord[0]["next_read"]["tool"],
            &coord[0]["next_action"]["tool"],
            coord[0]["action_template"].is_null()
        ),
        (&json!("triage_list"), &json!("triage_list"), true)
    );

    let mut sugg = vec![json!({
        "claim_state": "unclaimed_suggestion", "project_id": "p1", "task_id": "t1",
        "task_revision": 2, "next_action": {"tool": "work_claim", "arguments": {"expected_revision": 2}}
    })];
    enrich_section("eligible_suggestions", &mut sugg, &narrow);
    assert_eq!(
        (
            &sugg[0]["next_read"]["tool"],
            &sugg[0]["next_action"]["tool"],
            sugg[0]["action_template"].is_null()
        ),
        (&json!("service_info"), &json!("service_info"), true)
    );

    let mut out_rep = vec![json!({
        "kind": "outstanding_reply", "project_id": "p1", "message_id": "m1", "task_id": "t1"
    })];
    enrich_section("outstanding_replies", &mut out_rep, &narrow);
    assert_eq!(
        (
            &out_rep[0]["next_read"]["tool"],
            &out_rep[0]["next_read"]["arguments"]
        ),
        (&json!("session_inbox"), &json!({"project_id": "p1"}))
    );

    let policy_only = scoped_caps("read", &["worker"], &["my_work", "policy_get"]);
    let mut pol_claim = vec![json!({
        "claim_state": "active_claim", "project_id": "p1", "task_id": "t1",
        "attempt_id": "att-1", "attempt_revision": 2, "pending_policy_revision": 5
    })];
    enrich_section("active_claims", &mut pol_claim, &policy_only);
    assert_eq!(
        (
            &pol_claim[0]["next_read"]["tool"],
            pol_claim[0]["action_template"].is_null()
        ),
        (&json!("policy_get"), true)
    );
}

#[test]
fn returned_review_and_changed_generation_classify_cleanly() {
    let caps = CallerCapabilities::default();
    let mut returned = vec![json!({
        "kind": "returned_review", "project_id": "p1", "task_id": "t1", "task_revision": 5
    })];
    enrich_section("returned_reviews", &mut returned, &caps);
    assert_eq!(
        (
            &returned[0]["next_read"]["tool"],
            &returned[0]["next_read"]["arguments"]["detail_level"],
            &returned[0]["action_template"]["tool"],
            &returned[0]["action_template"]["callable"],
            &returned[0]["missing_inputs"][0]["field"],
        ),
        (
            &json!("task_context"),
            &json!("full"),
            &json!("work_claim"),
            &json!(false),
            &json!("policy_revision")
        )
    );

    let mut changed = vec![json!({
        "claim_state": "changed_generation", "project_id": "p1", "task_id": "t1",
        "attempt_id": "att-1", "task_revision": 5
    })];
    enrich_section("active_claims", &mut changed, &caps);
    assert_eq!(
        (
            &changed[0]["next_read"]["tool"],
            &changed[0]["action_template"]["tool"],
            &changed[0]["missing_inputs"][0]["field"],
        ),
        (
            &json!("work_resume"),
            &json!("work_takeover"),
            &json!("reason")
        )
    );
}

#[test]
fn complete_claim_idle_and_incomplete_scan_classify_cleanly() {
    let caps = CallerCapabilities::default();
    let mut ready = vec![json!({
        "claim_state": "unclaimed_suggestion", "project_id": "p1", "task_id": "t9",
        "task_revision": 1, "next_action": {"tool": "work_claim", "arguments": {"expected_revision": 1, "policy_revision": 2}}
    })];
    enrich_section("eligible_suggestions", &mut ready, &caps);
    assert_eq!(
        (
            &ready[0]["next_read"]["tool"],
            &ready[0]["action_template"]["tool"],
            &ready[0]["action_template"]["callable"],
            &ready[0]["next_action"]["tool"],
            &ready[0]["missing_inputs"],
        ),
        (
            &json!("task_context"),
            &json!("work_claim"),
            &json!(true),
            &json!("work_claim"),
            &json!([])
        )
    );

    let idle = format_idle();
    assert_eq!(
        (
            &idle["kind"],
            idle["next_read"].is_null(),
            idle["action_template"].is_null(),
            &idle["missing_inputs"],
            &idle["judgment_needed"]["required"],
        ),
        (&json!("idle"), true, true, &json!([]), &json!(false))
    );

    let cont = continuation_read(json!({"limit": 10, "cursor": "tok"}));
    let scan = format_incomplete_scan(Some("p1"), true, "truncated", Some(&cont));
    assert_eq!(
        (
            &scan["next_read"],
            &scan["next_action"],
            &scan["judgment_needed"]["required"]
        ),
        (&cont, &cont, &json!(false))
    );
}
