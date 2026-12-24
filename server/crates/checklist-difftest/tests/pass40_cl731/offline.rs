//! Offline verification of stale `tool_catalog.current: false` drift/reconnect
//! guidance, schema argument refusal, and server `recovery` / `reconciliation`
//! precedence with strict secret hygiene (runs without PG 19).

use checklist_api::base::mcp::recovery::{CallHint, OutcomeSpec, decorate_tool_reply};
use checklist_client_transport::mcp::listing::{
    Announced, DeclaredSnapshot, RECONNECT_GUIDANCE, STALE_GUIDANCE, listing,
};
use checklist_domain::{catalog_rules::validate_arguments, error_recovery::decorate_client_reply};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

pub(crate) fn run_stale_catalog_and_recovery_precedence() {
    verify_stale_catalog_drift_and_recovery();
    verify_reconnect_unconfirmed_catalog();
    verify_server_recovery_precedence_and_secret_hygiene();
    verify_client_recovery_operation_and_authority_rules();
}

fn verify_stale_catalog_drift_and_recovery() {
    let conv_old = Uuid::new_v4();
    let conv_new = Uuid::new_v4();
    let v1_resolve = json!({
        "name": "project_resolve",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}}
    });
    let v2_resolve = json!({
        "name": "project_resolve",
        "inputSchema": {
            "type": "object", "additionalProperties": false,
            "properties": {"project_id": {"type": "string"}}
        }
    });
    let v2_new_tool = json!({
        "name": "work_health_get",
        "inputSchema": {"type": "object", "additionalProperties": false, "properties": {}}
    });

    let mut announced = Announced::default();
    let v1_map = BTreeMap::from([("project_resolve", &v1_resolve)]);
    announced.listed(&json!(1), &[Some(conv_old)], &listing(&v1_map));

    let v2_map = BTreeMap::from([
        ("project_resolve", &v2_resolve),
        ("work_health_get", &v2_new_tool),
    ]);
    let mut old_info = service_info_reply();
    announced.guide(&mut old_info, conv_old, |_| listing(&v2_map));
    let drift = &old_info["result"]["structuredContent"]["tool_catalog"];
    assert_eq!(drift["current"], false, "{old_info}");
    assert_eq!(
        drift["changed_tools"],
        json!(["project_resolve", "work_health_get"])
    );
    assert_eq!(drift["next_step"], STALE_GUIDANCE);

    // Refusal branch: guessing an undeclared workspace_path fails strict schema check.
    let guessed = json!({"workspace_path": "/workspaces/checklist"});
    assert!(
        validate_arguments(&v2_resolve["inputSchema"], &guessed).is_err(),
        "project_resolve schema must refuse workspace_path"
    );

    // Success branch: fresh conversation lists v2 catalog -> drift guidance clears.
    announced.listed(&json!(2), &[Some(conv_new)], &listing(&v2_map));
    let mut fresh_info = service_info_reply();
    announced.guide(&mut fresh_info, conv_new, |_| listing(&v2_map));
    assert!(
        fresh_info["result"]["structuredContent"]
            .get("tool_catalog")
            .is_none(),
        "fresh conversation must have current catalog: {fresh_info}"
    );
}

fn verify_reconnect_unconfirmed_catalog() {
    let conv = Uuid::new_v4();
    let announced = Announced::from_declared(DeclaredSnapshot::default(), true);
    let mut reply = service_info_reply();
    announced.guide(&mut reply, conv, |_| BTreeMap::new());
    let tc = &reply["result"]["structuredContent"]["tool_catalog"];
    assert_eq!(tc["current"], false, "{reply}");
    assert_eq!(tc["changed_tools"], json!([]));
    assert_eq!(tc["next_step"], RECONNECT_GUIDANCE);
}

fn verify_server_recovery_precedence_and_secret_hygiene() {
    let synthetic_hex = "0123456789abcdef".repeat(4);
    let stale_args = json!({
        "project_id": "proj-1", "task_id": "task-1",
        "attempt_id": "att-1", "claim_token": &synthetic_hex, "progress": "lost"
    });
    let stale = decorate_err(
        "work_checkpoint",
        &stale_args,
        "STALE_CLAIM",
        json!({}),
        ("stale_inputs", true, "new_intent_after_change"),
    );
    assert!(!stale.to_string().contains(&synthetic_hex));
    let next = &stale["recovery"]["next_action"];
    assert_eq!(next["tool"], "work_resume");
    assert_eq!(next["callable"], true);
    assert_eq!(next["action_template"]["tool"], "work_takeover");
    assert_eq!(next["action_template"]["callable"], false);

    let cmd = "11111111-2222-4333-8444-555555555555";
    let conflict = decorate_err(
        "task_edit",
        &json!({"project_id": "proj-1", "task_id": "task-1", "command_id": cmd}),
        "IDEMPOTENCY_CONFLICT",
        json!({}),
        ("terminal_failure", false, "reconcile_original_intent"),
    );
    assert_eq!(
        conflict["recovery"]["next_action"]["tool"],
        "command_status"
    );
    assert_eq!(conflict["recovery"]["retry"]["retryable"], false);
    assert_eq!(
        conflict["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );

    let interrupted = decorate_err(
        "work_submit",
        &json!({"project_id": "proj-1", "command_id": cmd}),
        "OPERATION_INTERRUPTED",
        json!({"recoverable": true}),
        ("rejected_before_execution", true, "reuse_original_intent"),
    );
    assert_eq!(
        interrupted["recovery"]["retry"]["intent_policy"],
        "reuse_original_intent"
    );
    assert_eq!(
        interrupted["recovery"]["next_action"]["tool"],
        "command_status"
    );
}

fn verify_client_recovery_operation_and_authority_rules() {
    let cmd = "22222222-3333-4444-8555-666666666666";
    let op_nf = decorate_client_reply(
        json!({
            "jsonrpc": "2.0", "id": 1,
            "result": {"isError": true, "structuredContent": {
                "error": {"code": "OPERATION_NOT_FOUND", "message": "gone", "details": {}}
            }}
        }),
        Some(cmd),
    );
    let sc = &op_nf["result"]["structuredContent"];
    assert_eq!(sc["recovery"]["next_action"]["tool"], "command_status");
    assert_eq!(
        sc["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );

    let auth = decorate_client_reply(
        json!({
            "jsonrpc": "2.0", "id": 2,
            "result": {"isError": true, "structuredContent": {
                "command_id": cmd,
                "error": {"code": "RECEIPT_UNAVAILABLE", "message": "changed",
                          "details": {"reason": "authority_changed", "retryable": false}}
            }}
        }),
        Some(cmd),
    );
    let auth_sc = &auth["result"]["structuredContent"];
    assert_eq!(
        auth_sc["recovery"]["retry"]["intent_policy"],
        "do_not_retry"
    );
    assert_eq!(auth_sc["recovery"]["next_action"]["tool"], "service_info");
}

fn service_info_reply() -> Value {
    let body = json!({"status": "ok"});
    json!({
        "jsonrpc": "2.0", "id": 7,
        "result": {
            "isError": false,
            "content": [{"type": "text", "text": body.to_string()}],
            "structuredContent": body
        }
    })
}

fn decorate_err(
    tool: &str,
    args: &Value,
    code: &str,
    details: Value,
    (outcome, retryable, policy): (&str, bool, &str),
) -> Value {
    let sc = json!({"error": {"code": code, "details": details}});
    let mut reply = json!({
        "isError": true,
        "content": [{"type": "text", "text": sc.to_string()}],
        "structuredContent": sc
    });
    decorate_tool_reply(
        &mut reply,
        &CallHint {
            tool,
            read_only: false,
            args,
        },
        OutcomeSpec {
            code: code.to_owned(),
            write_outcome: json!(outcome),
            retryable,
            intent_policy: json!(policy),
        },
    );
    reply["structuredContent"].take()
}
