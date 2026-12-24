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

fn readonly_worker_caps(tools: &[&str]) -> super::super::queries::PagedValues {
    let caps = json!(tools);
    let live = LiveAgentActions::from_row(
        "p1".into(),
        1,
        "read".into(),
        json!(["worker"]),
        [caps.clone(), caps.clone(), caps.clone(), caps],
        None,
    );
    pv(CallerCapabilities::encode_live(&[live]))
}

fn failed_cleanup_row(allowed: bool) -> Value {
    json!({
        "kind": "failed_cleanup", "priority_rank": 6, "project_id": "p1",
        "cleanup_job_id": "job-stuck-1", "task_id": "t9", "key": "CL-9",
        "title": "Done ticket", "cause": "done_evidence", "revision": 1,
        "state": "failed", "last_error_code": "OBJECT_EFFECT_UNPROVED",
        "attempt_count": 4, "pending_count": 1, "pending_bytes": 512,
        "agent_rule_changes_allowed": allowed,
        "responsible_role": if allowed { "worker" } else { "owner" },
        "reason": "Cleanup job job-stuck-1 stopped: OBJECT_EFFECT_UNPROVED."
    })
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
    input.paged.insert(
        "_caller_capabilities",
        readonly_worker_caps(&["my_work", "triage_list"]),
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

#[test]
fn my_work_surfaces_failed_cleanup_with_retry_template() {
    let page = make_page(20, None);
    let mut input = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    input
        .paged
        .insert("failed_cleanups", pv(vec![failed_cleanup_row(true)]));
    let reply = assemble_reply(input).unwrap();
    assert_eq!(reply["counts"]["failed_cleanups"], 1);
    assert_eq!(reply["counts"]["urgent_attention"], 1);
    let rec = &reply["recommended_next_step"];
    assert_eq!(rec["kind"], "failed_cleanup");
    assert_eq!(rec["cleanup_job_id"], "job-stuck-1");
    assert_eq!(rec["next_read"]["tool"], "cleanup_job_get");
    assert_eq!(rec["next_action"]["tool"], "cleanup_job_get");
    assert_eq!(rec["action_template"]["tool"], "cleanup_job_retry");
    assert_eq!(rec["action_template"]["callable"], true);
    assert_eq!(rec["action_template"]["requires_prior_read"], true);
    assert_eq!(
        rec["action_template"]["arguments"],
        json!({"project_id": "p1", "cleanup_job_id": "job-stuck-1", "expected_revision": 1})
    );
    assert_eq!(rec["judgment_needed"]["owner_or_agent"], "agent");
}

#[test]
fn my_work_failed_cleanup_respects_owner_only_and_readonly_grants() {
    let page = make_page(20, None);
    let mut owner_in = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    owner_in
        .paged
        .insert("failed_cleanups", pv(vec![failed_cleanup_row(false)]));
    let orec = &assemble_reply(owner_in).unwrap()["recommended_next_step"];
    assert_eq!(orec["kind"], "failed_cleanup");
    assert_eq!(orec["next_read"]["tool"], "task_context");
    assert!(orec["action_template"].is_null());
    assert_eq!(orec["judgment_needed"]["owner_or_agent"], "owner");

    let mut ro_in = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    ro_in.paged.insert(
        "_caller_capabilities",
        readonly_worker_caps(&["my_work", "cleanup_job_get"]),
    );
    ro_in
        .paged
        .insert("failed_cleanups", pv(vec![failed_cleanup_row(true)]));
    let ro_rec = &assemble_reply(ro_in).unwrap()["recommended_next_step"];
    assert_eq!(ro_rec["next_read"]["tool"], "cleanup_job_get");
    assert!(ro_rec["action_template"].is_null());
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
