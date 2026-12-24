//! Unit tests for `my_work` callable `next_read`, `action_template`,
//! `missing_inputs`, `judgment_needed`, and live capability filtering (CL-722).

use super::super::delivery::ScannedDeliveries;
use super::super::rank::assemble_reply;
use super::{base_input, make_page, pv, row};
use checklist_store_core::{agent_actions::LiveAgentActions, next_actions::CallerCapabilities};
use serde_json::{Value, json};

#[test]
fn my_work_delivery_and_reply_preserve_route_and_open_before_ack() {
    let page = make_page(20, None);
    let mut reply_row = row("rep", 30, "agent", "note", false);
    reply_row.expected_response = Some(json!({
        "state": "pending",
        "sender_session_id": "other",
        "responsible_role": "handler",
        "recipients": [{"session_id": "s1", "role": "handler", "state": "pending"}],
    }));
    let rows = vec![reply_row, row("ord", 10, "agent", "note", false)];
    let queued = ScannedDeliveries {
        scanned_count: rows.len(),
        rows,
        ..ScannedDeliveries::default()
    };
    let reply =
        assemble_reply(base_input(&page, 20, queued, ScannedDeliveries::default())).unwrap();
    let rec = &reply["recommended_next_step"];
    assert_eq!(rec["kind"], "expected_reply");
    assert_eq!(rec["next_read"]["tool"], "session_inbox");
    assert_eq!(rec["next_read"]["callable"], true);
    assert_eq!(
        rec["read_route"]["arguments"],
        json!({"project_id": "p1", "delivery_id": "del-rep"})
    );
    assert_eq!(rec["next_action"]["tool"], "session_inbox");
    assert_eq!(rec["action_template"]["tool"], "message_send");
    assert_eq!(rec["action_template"]["callable"], false);
    assert_eq!(rec["missing_inputs"][0]["field"], "body");
    assert_eq!(rec["judgment_needed"]["owner_or_agent"], "agent");

    let ord = &reply["messages"]["ordinary"][0];
    assert_eq!(ord["next_read"]["tool"], "session_inbox");
    assert_eq!(ord["next_action"]["tool"], "session_inbox");
    assert_eq!(ord["action_template"]["tool"], "message_ack");
    assert_eq!(ord["action_template"]["requires_prior_read"], true);
}

#[test]
fn my_work_policy_claim_and_resource_wait_replace_incomplete_checkpoint() {
    let page = make_page(20, None);
    let mut input = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    input.paged.insert(
        "active_claims",
        pv(vec![json!({
            "claim_state": "active_claim", "project_id": "p1", "task_id": "t2",
            "key": "CL-2", "title": "Policy gated", "attempt_id": "att-2",
            "attempt_revision": 4, "pending_policy_revision": 7,
            "responsible_role": "implementer", "reason": "Pending policy revision 7."
        })]),
    );
    input.paged.insert(
        "waits",
        pv(vec![json!({
            "kind": "resource_wait", "project_id": "p1", "task_id": "t2",
            "attempt_id": "att-2", "attempt_revision": 4, "label": "pg-slot",
            "responsible_role": "implementer", "reason": "Waiting on pg-slot"
        })]),
    );
    let reply = assemble_reply(input).unwrap();
    let claim = &reply["active_claims"][0];
    assert_eq!(claim["next_read"]["tool"], "task_context");
    assert_eq!(claim["next_action"]["tool"], "task_context");
    assert_eq!(claim["action_template"]["tool"], "work_checkpoint");
    assert!(
        claim["action_template"]["arguments"]
            .get("claim_token")
            .is_none()
    );

    let wait = &reply["waits"][0];
    assert_eq!(wait["next_read"]["tool"], "task_context");
    assert_eq!(wait["next_action"]["tool"], "task_context");
    assert_eq!(wait["action_template"]["tool"], "work_checkpoint");
}

#[test]
fn my_work_respects_encoded_live_caller_capabilities_and_never_emits_internal_key() {
    let page = make_page(20, None);
    let mut input = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    let caps = json!(["my_work", "triage_list"]);
    let live = LiveAgentActions::from_row(
        "p1".into(),
        1,
        "read".into(),
        json!(["worker"]),
        [caps.clone(), caps.clone(), caps.clone(), caps],
        None,
    );
    input.paged.insert(
        "_caller_capabilities",
        pv(CallerCapabilities::encode_live(&[live])),
    );
    input.paged.insert(
        "coordination",
        pv(vec![json!({
            "project_id": "p1", "triage_id": "tr-1", "key": "CL-T1", "name": "Pass",
            "revision": 3, "recovery_required": true, "responsible_role": "coordinator",
            "reason": "Generation changed"
        })]),
    );
    let reply = assemble_reply(input).unwrap();
    assert!(reply.get("_caller_capabilities").is_none());
    assert!(reply["sections"].get("_caller_capabilities").is_none());
    let coord = &reply["coordination"][0];
    assert_eq!(coord["next_read"]["tool"], "triage_list");
    assert_eq!(coord["next_action"]["tool"], "triage_list");
    assert!(coord["action_template"].is_null());
    assert_eq!(
        reply["recommended_next_step"]["next_read"]["tool"],
        "triage_list"
    );
    assert!(reply["recommended_next_step"]["action_template"].is_null());
    assert_no_claim_token_value(&reply);
}

fn assert_no_claim_token_value(val: &Value) {
    match val {
        Value::Object(map) => {
            for (k, v) in map {
                assert_ne!(k, "claim_token", "must never emit claim_token field: {val}");
                assert_no_claim_token_value(v);
            }
        }
        Value::Array(items) => items.iter().for_each(assert_no_claim_token_value),
        _ => {}
    }
}
