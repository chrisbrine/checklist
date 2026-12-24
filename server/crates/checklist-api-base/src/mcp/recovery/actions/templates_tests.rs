//! Unit tests for policy-ack, checkpoint, claim-recovery, and stale-claim templates (CL-722).

use super::super::super::CallHint;
use super::super::next_action as dispatch;
use serde_json::{Value, json};

#[test]
fn policy_ack_and_checkpoint_required_return_callable_read_and_credential_free_template() {
    let args = json!({
        "project_id": "proj-1",
        "attempt_id": "att-1",
        "claim_token": "secret-token-never-echo"
    });
    let ack = dispatch(
        &CallHint {
            tool: "work_submit",
            read_only: false,
            args: &args,
        },
        "POLICY_ACK_REQUIRED",
        &json!({"next_tool": "policy_acknowledge", "policy_revision": 4}),
        &Value::Null,
    )
    .unwrap();
    let ack_fields: Vec<&str> = ack["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["field"].as_str())
        .collect();
    assert_eq!(ack["tool"], "policy_get");
    assert_eq!(ack["kind"], "read");
    assert_eq!(ack["callable"], true);
    assert_eq!(ack["action_template"]["tool"], "policy_acknowledge");
    assert_eq!(ack["action_template"]["callable"], false);
    assert_eq!(ack_fields, vec!["claim_token", "reason"]);
    assert!(!ack.to_string().contains("secret-token-never-echo"));

    let cp = dispatch(
        &CallHint {
            tool: "policy_acknowledge",
            read_only: false,
            args: &args,
        },
        "CHECKPOINT_REQUIRED",
        &json!({}),
        &Value::Null,
    )
    .unwrap();
    let cp_fields: Vec<&str> = cp["missing_inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m["field"].as_str())
        .collect();
    assert_eq!(cp["tool"], "policy_get");
    assert_eq!(cp["callable"], true);
    assert_eq!(cp["action_template"]["tool"], "work_checkpoint");
    assert_eq!(cp_fields, vec!["claim_token", "progress"]);
    assert!(!cp.to_string().contains("secret-token-never-echo"));
}

#[test]
fn claim_recovery_and_stale_claim_distinguish_read_from_incomplete_takeover() {
    let args = json!({
        "project_id": "proj-1",
        "task_id": "CL-9",
        "attempt_id": "att-9",
        "claim_token": "secret-tok"
    });
    let rec = dispatch(
        &CallHint {
            tool: "work_claim",
            read_only: false,
            args: &args,
        },
        "CLAIM_RECOVERY_REQUIRED",
        &json!({"current_revision": 3, "holder_is_caller": true}),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(rec["tool"], "work_takeover");
    assert_eq!(rec["callable"], false);
    assert_eq!(rec["needs_agent_input"], true);
    assert_eq!(rec["next_read"]["tool"], "work_resume");
    assert_eq!(rec["missing_inputs"][0]["field"], "reason");
    assert!(!rec.to_string().contains("secret-tok"));

    let stale = dispatch(
        &CallHint {
            tool: "work_checkpoint",
            read_only: false,
            args: &args,
        },
        "STALE_CLAIM",
        &json!({}),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(stale["tool"], "work_resume");
    assert_eq!(stale["callable"], true);
    assert_eq!(stale["action_template"]["tool"], "work_takeover");
    assert!(!stale.to_string().contains("secret-tok"));
}

fn stale_hint(args: &Value) -> CallHint<'_> {
    CallHint {
        tool: "work_checkpoint",
        read_only: false,
        args,
    }
}

fn stale_args() -> Value {
    json!({
        "project_id": "proj-1",
        "attempt_id": "att-9",
        "claim_token": "secret-tok-never-echo"
    })
}

#[test]
fn stale_claim_another_holder_guides_context_first() {
    let args = stale_args();
    let other = dispatch(
        &stale_hint(&args),
        "STALE_CLAIM",
        &json!({
            "stale_reason": "another_holder",
            "task_id": "CL-9",
            "current_revision": 4,
            "holder_session_id": "sess-other"
        }),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(other["tool"], "task_context");
    assert_eq!(other["callable"], true);
    assert_eq!(other["arguments"]["task_id"], "CL-9");
    assert!(other["action_template"].is_null());
    assert!(!other.to_string().contains("secret-tok-never-echo"));
}

#[test]
fn stale_claim_same_conversation_guides_takeover() {
    let args = stale_args();
    let same_conv = dispatch(
        &stale_hint(&args),
        "STALE_CLAIM",
        &json!({
            "stale_reason": "same_conversation_new_session",
            "task_id": "CL-9",
            "current_revision": 4,
            "same_conversation": true
        }),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(same_conv["tool"], "work_resume");
    assert_eq!(same_conv["callable"], true);
    assert_eq!(same_conv["arguments"]["task_id"], "CL-9");
    assert_eq!(same_conv["action_template"]["tool"], "work_takeover");
    assert_eq!(
        same_conv["action_template"]["arguments"]["expected_revision"],
        4
    );
    assert_eq!(same_conv["missing_inputs"][0]["field"], "reason");
    assert!(!same_conv.to_string().contains("secret-tok-never-echo"));
}

#[test]
fn stale_claim_ended_attempt_branches_by_ticket_state() {
    let args = stale_args();
    let hint = stale_hint(&args);
    let ended_open = dispatch(
        &hint,
        "STALE_CLAIM",
        &json!({
            "stale_reason": "ended_attempt",
            "task_id": "CL-9",
            "attempt_state": "released",
            "current_attempt_id": null,
            "current_revision": 5,
            "ticket_status_category": "queued"
        }),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(ended_open["tool"], "work_resume");
    assert_eq!(ended_open["callable"], true);
    assert_eq!(ended_open["action_template"]["tool"], "work_claim");
    assert_eq!(
        ended_open["action_template"]["arguments"]["expected_revision"],
        5
    );
    assert!(!ended_open.to_string().contains("secret-tok-never-echo"));

    let ended_done = dispatch(
        &hint,
        "STALE_CLAIM",
        &json!({
            "stale_reason": "ended_attempt",
            "task_id": "CL-9",
            "attempt_state": "submitted",
            "current_attempt_id": null,
            "current_revision": 6,
            "ticket_status_category": "done"
        }),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(ended_done["tool"], "work_resume");
    assert!(ended_done["action_template"].is_null());

    let ended_prior = dispatch(
        &hint,
        "STALE_CLAIM",
        &json!({
            "stale_reason": "ended_attempt",
            "task_id": "CL-9",
            "attempt_state": "active",
            "same_store": false,
            "current_revision": 6
        }),
        &Value::Null,
    )
    .unwrap();
    assert_eq!(ended_prior["tool"], "work_resume");
    assert_eq!(ended_prior["action_template"]["tool"], "work_recover");
}
