//! Unit tests for CL-821 earlier-session and superseded Triage ranking in `my_work`.

use super::super::delivery::ScannedDeliveries;
use super::super::rank::assemble_reply;
use super::{base_input, make_page, pv};
use checklist_store_core::{agent_actions::LiveAgentActions, next_actions::CallerCapabilities};
use serde_json::{Value, json};

fn caps_for(tools: &[&str], permission: &str) -> super::super::queries::PagedValues {
    let caps = json!(tools);
    let live = LiveAgentActions::from_row(
        "p1".into(),
        1,
        permission.into(),
        json!(["worker", "orchestrator"]),
        [caps.clone(), caps.clone(), caps.clone(), caps],
        None,
    );
    pv(CallerCapabilities::encode_live(&[live]))
}

fn earlier_session_item() -> Value {
    json!({
        "project_id": "p1", "triage_id": "tr-1", "key": "CL-T168", "name": "Release pass",
        "revision": 7, "member_count": 3, "progress": "in progress",
        "kind": "earlier_session_triage",
        "recovery_required": true,
        "held_by_earlier_session": true,
        "earlier_session_id": "old-sess-1",
        "orchestration_id": "orch-1",
        "orchestration_connection": "earlier_session",
        "responsible_role": "coordinator",
        "reason": "This verified conversation still holds active Triage CL-T168 under earlier session old-sess-1; explicit takeover required.",
        "takeover_command": {
            "method": "triage_orchestrate",
            "arguments": {
                "project_id": "p1", "triage_id": "tr-1", "action": "takeover",
                "expected_revision": 7,
                "reason": "Same verified native conversation continuing Triage CL-T168 from earlier session old-sess-1"
            }
        }
    })
}

#[test]
fn my_work_surfaces_earlier_session_triage_with_takeover_command_not_resume() {
    let page = make_page(20, None);
    let mut input = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    input.paged.insert(
        "_caller_capabilities",
        caps_for(
            &["my_work", "triage_overview", "triage_orchestrate"],
            "write",
        ),
    );
    input
        .paged
        .insert("coordination", pv(vec![earlier_session_item()]));

    let reply = assemble_reply(input).unwrap();
    assert_takeover_coord(&reply["coordination"][0]);
    assert_takeover_recommended(&reply["recommended_next_step"]);
}

fn assert_takeover_coord(coord: &Value) {
    assert_eq!(coord["held_by_earlier_session"], true);
    assert_eq!(coord["earlier_session_id"], "old-sess-1");
    assert_eq!(coord["orchestration_connection"], "earlier_session");
    assert_eq!(coord["next_read"]["tool"], "triage_overview");
    assert_eq!(coord["action_template"]["tool"], "triage_orchestrate");
    assert_eq!(coord["action_template"]["arguments"]["action"], "takeover");
    assert_eq!(coord["action_template"]["arguments"]["triage_id"], "tr-1");
    assert_eq!(
        coord["action_template"]["arguments"]["expected_revision"],
        7
    );
    assert_eq!(coord["next_action"]["tool"], "triage_orchestrate");
    assert_eq!(coord["next_action"]["arguments"]["action"], "takeover");
    assert_eq!(coord["takeover_command"]["arguments"]["action"], "takeover");
}

fn assert_takeover_recommended(rec: &Value) {
    assert_eq!(rec["kind"], "earlier_session_triage");
    assert_eq!(rec["triage_id"], "tr-1");
    assert_eq!(rec["next_action"]["arguments"]["action"], "takeover");
    assert_eq!(rec["action_template"]["arguments"]["action"], "takeover");
}

#[test]
fn my_work_omits_takeover_command_without_grant_and_clears_resume_on_superseded() {
    let page = make_page(20, None);
    let mut ro = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    ro.paged.insert(
        "_caller_capabilities",
        caps_for(&["my_work", "triage_list"], "read"),
    );
    ro.paged
        .insert("coordination", pv(vec![earlier_session_item()]));
    let ro_reply = assemble_reply(ro).unwrap();
    let ro_coord = &ro_reply["coordination"][0];
    assert!(ro_coord["takeover_command"].is_null());
    assert!(ro_coord["action_template"].is_null());
    assert_eq!(ro_coord["next_action"]["tool"], "triage_list");

    let mut sup = base_input(
        &page,
        20,
        ScannedDeliveries::default(),
        ScannedDeliveries::default(),
    );
    sup.paged.insert(
        "_caller_capabilities",
        caps_for(
            &["my_work", "triage_overview", "triage_orchestrate"],
            "write",
        ),
    );
    sup.paged.insert(
        "coordination",
        pv(vec![json!({
            "project_id": "p1", "triage_id": "tr-1", "key": "CL-T168", "name": "Release pass",
            "revision": 7, "recovery_required": true, "superseded_by_newer_session": true,
            "orchestration_connection": "recovery_required", "responsible_role": "coordinator",
            "reason": "A newer live session of this verified conversation exists."
        })]),
    );
    let sup_reply = assemble_reply(sup).unwrap();
    let sup_coord = &sup_reply["coordination"][0];
    assert!(sup_coord["action_template"].is_null());
    assert_ne!(sup_coord["next_action"]["tool"], "triage_orchestrate");
}
