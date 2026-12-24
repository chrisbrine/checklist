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
