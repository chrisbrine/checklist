//! `command_status` recovery guidance builders for source-capture operations.

use super::super::source::{CaptureFailure, failure_reply};
use super::{read::read_result, reconcile::OperationRead, setup_result};
use crate::commands::canonical_id;
use checklist_client_transport::mcp::unknown_outcome_for;
use serde_json::{Value, json};
use uuid::Uuid;

const OP_NF: &str = "Operation handle was not found; the source capture may already have applied. Call command_status with the original command_id and project_id before retrying instead of resubmitting a duplicate capture.";
const WAIT_UNC: &str = "Source capture wait outcome is uncertain; the registration command may already have applied. Call command_status with this command_id and project_id before retrying instead of resubmitting a duplicate capture.";
const CMD_DESC: &str = "Read the durable command receipt without duplicating the source capture.";
const SCOPE_DESC: &str = "Verify active session scope, then call command_status with the original command_id before retrying work_source_capture.";

pub(super) fn uncertain_reconcile_reply(op: OperationRead) -> Value {
    let p = op.proj.as_deref();
    let mut r =
        unknown_outcome_for(Value::Null, op.cmd, Some("work_source_capture"), p)["result"].take();
    decorate_uncertain_wait(&mut r, op.cmd, p);
    json!({"jsonrpc": "2.0", "id": op.id, "result": read_result(op.cmd, r, op.wait)})
}

pub(in crate::commands::mcp::channel) fn operation_not_found_failure(
    cmd: Option<Uuid>,
    proj: Option<&str>,
) -> CaptureFailure {
    let base = json!({"lookup_tool": "command_status", "next_step": OP_NF});
    CaptureFailure::RefusedDetailed {
        code: "OPERATION_NOT_FOUND".into(),
        message: OP_NF.into(),
        details: with_scope(base, cmd, proj),
    }
}

pub(in crate::commands::mcp::channel) fn source_failure_reply(
    id: Value,
    err: CaptureFailure,
) -> Value {
    let mut reply = failure_reply(id, err);
    let data = &mut reply["result"]["structuredContent"];
    if data["error"]["code"] != "OPERATION_NOT_FOUND" {
        return reply;
    }
    let d = &data["error"]["details"];
    let cmd = d["command_id"].as_str().and_then(|s| canonical_id(s).ok());
    let proj = d["project_id"].as_str().map(str::to_owned);
    let spec = ("OPERATION_NOT_FOUND", "unknown", "operation_id", false);
    data["write_outcome"] = json!("unknown");
    data["recovery"] = recovery_obj(spec, OP_NF, cmd_action(cmd, proj.as_deref()));
    data["reconciliation"] = reconciliation_obj(cmd, proj.as_deref(), OP_NF);
    reply
}

pub(super) fn deferred_unavailable_result(cmd: Uuid, proj: Option<&str>) -> Value {
    let spec = ("RECEIPT_UNAVAILABLE", "accepted", "command_id", true);
    let recovery = recovery_obj(spec, WAIT_UNC, cmd_action(Some(cmd), proj));
    let rec = reconciliation_obj(Some(cmd), proj, WAIT_UNC);
    setup_result(json!({
        "command_id": cmd, "operation_id": cmd, "command_outcome": "accepted",
        "state": "running", "waiting_reason": "receipt_unavailable",
        "next_step": WAIT_UNC, "recovery": recovery, "reconciliation": rec,
    }))
}

pub(super) fn decorate_uncertain_wait(result: &mut Value, cmd: Uuid, proj: Option<&str>) {
    let data = &mut result["structuredContent"];
    if data["command_outcome"] != "unknown" {
        return;
    }
    data["next_step"] = json!(WAIT_UNC);
    if let Some(rec) = data.get_mut("recovery").and_then(Value::as_object_mut) {
        rec.insert("next_action".into(), cmd_action(Some(cmd), proj));
        if let Some(retry) = rec.get_mut("retry").and_then(Value::as_object_mut) {
            retry.insert("advice".into(), json!(WAIT_UNC));
        }
    }
    data["reconciliation"] = reconciliation_obj(Some(cmd), proj, WAIT_UNC);
}

fn recovery_obj(spec: (&str, &str, &str, bool), advice: &str, next: Value) -> Value {
    json!({
        "code": spec.0, "write_outcome": spec.1, "affected": {"field": spec.2, "resource": "operation"},
        "retry": {"retryable": spec.3, "intent_policy": "reconcile_original_intent", "advice": advice},
        "next_action": next,
    })
}

fn cmd_action(cmd: Option<Uuid>, proj: Option<&str>) -> Value {
    match cmd {
        Some(c) => json!({
            "tool": "command_status", "kind": "read",
            "arguments": with_scope(json!({}), Some(c), proj), "description": CMD_DESC,
        }),
        None => json!({
            "tool": "service_info", "kind": "read", "arguments": {}, "description": SCOPE_DESC,
        }),
    }
}

fn reconciliation_obj(cmd: Option<Uuid>, proj: Option<&str>, action: &str) -> Value {
    let stop = json!({"stop": false, "reason": "reconcile_before_retry", "action": action});
    let base = json!({
        "outcome": "uncertain", "definitive": false, "identity_scope": {"audience": "agent"},
        "next_read": cmd_action(cmd, proj), "stop_condition": stop,
    });
    with_scope(base, cmd, proj)
}

fn with_scope(mut val: Value, cmd: Option<Uuid>, proj: Option<&str>) -> Value {
    if let Some(c) = cmd {
        val["command_id"] = json!(c);
    }
    if let Some(p) = proj {
        val["project_id"] = json!(p);
    }
    val
}
