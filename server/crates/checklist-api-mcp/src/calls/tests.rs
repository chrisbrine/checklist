use super::{
    apply_check_start_meta, check_tool_arguments, is_read_only_call, receipt_wait,
    reject_integration_credentials,
};
use crate::output::{decorate_reply, settled_reply, tool_failure, tool_result};
use crate::{McpResultFormat, ToolOutput};
use axum::http::StatusCode;
use checklist_api_catalog::find_tool;
use checklist_api_registry_core::wire_receipt;
use checklist_store_admission::{Operation, OperationState, Receipt, ReceiptOutcome};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

#[test]
fn metadata_attachment_read_is_read_only_and_never_stamped_applied() {
    let dec = |a: &Value, r| {
        let ro = is_read_only_call("attachment_read", a);
        decorate_reply("attachment_read", ro, a, r, false)["structuredContent"].take()
    };
    let meta = json!({"project_id": "p", "representation": "metadata"});
    for a in [json!({"project_id": "p"}), meta] {
        assert!(is_read_only_call("attachment_read", &a));
        assert!(
            dec(&a, tool_result(false, json!({})))
                .get("write_outcome")
                .is_none()
        );
        let nf = tool_failure(ReadError::Rule("NOT_FOUND", json!({"field": "id"})));
        assert_eq!(dec(&a, nf)["write_outcome"], "rejected_before_execution");
    }
    let orig = json!({"project_id": "p", "representation": "original"});
    let ok = tool_result(false, json!({"command_outcome": "succeeded"}));
    assert!(!is_read_only_call("attachment_read", &orig));
    assert_eq!(dec(&orig, ok)["write_outcome"], "applied");
}

#[test]
fn every_scoped_tool_rejects_present_invalid_projects() {
    let bad = json!([null, 7, true, {}, [], "", "a\n", "p".repeat(513)]);
    for tool in checklist_api_catalog::tools()
        .iter()
        .filter(|t| t.schema["properties"].get("project_id").is_some())
    {
        assert!(check_tool_arguments(tool, &json!({"project_id":"old-project-id"})).is_ok());
        assert!(check_tool_arguments(tool, &json!({})).is_ok());
        for project in bad.as_array().unwrap() {
            let err = check_tool_arguments(tool, &json!({"project_id":project})).unwrap_err();
            assert_eq!(err["field"], "project_id", "{}", tool.name);
        }
    }
}

#[test]
fn deletion_example_uses_the_mcp_wait_parameter() {
    let example: Value = serde_json::from_str(include_str!(
        "../../../../../examples/media-round-deletion.json"
    ))
    .unwrap();
    let mut args = example["operation_wait"]["params"].clone();
    let wait = find_tool("operation_wait").unwrap();
    assert!(check_tool_arguments(wait, &args).is_ok());
    args["timeout_seconds"] = json!(0.25);
    assert_eq!(
        receipt_wait("operation_wait", &args).unwrap(),
        Some(Duration::from_millis(250))
    );
}

#[test]
fn integration_mcp_pre_scan_rejects_raw_credentials_and_allows_non_integration_hashes() {
    let raw = json!({
        "provider_id": "github",
        "setup_method": "vault_reference",
        "vault_secret_name": "ghp_1234567890abcdefghijklmnopqrstuvwxyz"
    });
    let refused =
        reject_integration_credentials("integration_connect", &raw, McpResultFormat::LegacyDual)
            .expect("raw GitHub token must be refused");
    assert_eq!(refused["isError"], true);
    assert_eq!(
        refused["structuredContent"]["error"]["code"],
        "INTEGRATION_CREDENTIAL_IN_MCP_ARG"
    );
    assert!(!refused.to_string().contains("ghp_1234567890"));

    let safe = json!({
        "provider_id": "github",
        "setup_method": "vault_reference",
        "vault_secret_name": "CHECKLIST_GITHUB_TOKEN"
    });
    assert!(
        reject_integration_credentials("integration_connect", &safe, McpResultFormat::LegacyDual)
            .is_none()
    );
    let sha = json!({"sha256": "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"});
    assert!(
        reject_integration_credentials("work_submit", &sha, McpResultFormat::LegacyDual).is_none()
    );
}

#[test]
fn integration_check_start_mcp_reply_is_accepted_with_run_id_joined_and_await_reconciliation() {
    assert_accepted_check_start_case(OperationState::Queued, "queued", false);
    assert_accepted_check_start_case(OperationState::Running, "running", true);
}

fn assert_accepted_check_start_case(state: OperationState, state_str: &str, joined: bool) {
    let op_id = Uuid::new_v4();
    let cmd_id = Uuid::new_v4().to_string();
    let receipt = Receipt {
        command_id: cmd_id.clone(),
        outcome: ReceiptOutcome::Operation(Operation {
            id: op_id,
            revision: 1,
            state,
            outcome_unknown: false,
            recoverable: false,
        }),
    };
    let (status, mut wire) = wire_receipt(receipt, true, None, None);
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(wire["command_outcome"], "accepted");

    apply_check_start_meta(
        &mut wire,
        "run-mcp-42",
        joined,
        Some("project"),
        Some("proj-a"),
    );
    let mut out = ToolOutput {
        receipt_id: Some(cmd_id.clone()),
        ..ToolOutput::default()
    };
    let settled = settled_reply(status, wire, McpResultFormat::LegacyDual, &mut out);
    assert!(!out.applied_receipt);
    let args = json!({"scope": "project", "project_id": "proj-a"});
    let decorated = decorate_reply("integration_check_start", false, &args, settled, false);
    assert_eq!(decorated["isError"], false);
    assert_accepted_reconciliation(
        &decorated["structuredContent"],
        (&cmd_id, &op_id.to_string(), state_str),
        joined,
    );
}

fn assert_accepted_reconciliation(
    sc: &Value,
    (cmd_id, op_id, state_str): (&str, &str, &str),
    joined: bool,
) {
    assert_eq!(
        json!({
            "command_id": sc["command_id"],
            "command_outcome": sc["command_outcome"],
            "operation_id": sc["operation_id"],
            "run_id": sc["run_id"],
            "joined": sc["joined"],
            "data": sc["data"],
            "write_outcome": sc["write_outcome"],
        }),
        json!({
            "command_id": cmd_id,
            "command_outcome": "accepted",
            "operation_id": op_id,
            "run_id": "run-mcp-42",
            "joined": joined,
            "data": {
                "id": op_id,
                "operation_id": op_id,
                "run_id": "run-mcp-42",
                "joined": joined,
                "scope": "project",
                "project_id": "proj-a",
                "state": state_str,
                "revision": 1,
            },
            "write_outcome": "accepted",
        })
    );
    assert_eq!(
        json!({
            "recovery_code": sc["recovery"]["code"],
            "intent_policy": sc["recovery"]["retry"]["intent_policy"],
            "next_action_tool": sc["recovery"]["next_action"]["tool"],
            "definitive": sc["reconciliation"]["definitive"],
            "stop": sc["reconciliation"]["stop_condition"]["stop"],
            "stop_reason": sc["reconciliation"]["stop_condition"]["reason"],
            "next_read_tool": sc["reconciliation"]["next_read"]["tool"],
        }),
        json!({
            "recovery_code": "OPERATION_ACCEPTED",
            "intent_policy": "wait_for_operation",
            "next_action_tool": "operation_wait",
            "definitive": false,
            "stop": false,
            "stop_reason": "await_terminal",
            "next_read_tool": "operation_wait",
        })
    );
}
