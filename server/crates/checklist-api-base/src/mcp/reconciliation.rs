//! Canonical bounded write reconciliation and lock-contention metadata (CL-661, CL-512).

use super::recovery::{
    CallHint,
    builders::{action, command_status_action, operation_get_action, project_list_action},
    reads::{receipt_resource_read, resource_read},
    targets::{is_auth_denied, is_unscoped_tool, safe_id, safe_uuid},
};
use axum::{Json, http::{HeaderValue, StatusCode, header}, response::{IntoResponse, Response}};
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, Default)]
pub struct ReconciliationContext<'a> {
    pub method: Option<&'a str>, pub project_id: Option<&'a str>,
    pub command_id: Option<&'a str>, pub operation_id: Option<&'a str>, pub audience: Option<&'a str>,
}
struct Classification {
    outcome: &'static str, definitive: bool, stop: bool, reason: &'static str, action: &'static str,
}
/// True for transient PostgreSQL lock/serialization/deadlock contention (CL-512).
pub fn is_lock_contention(sqlstate: Option<&str>) -> bool {
    matches!(sqlstate, Some("55P03" | "40001" | "40P01"))
}
/// Structured details for transient lock-contention `STORE_UNAVAILABLE` replies.
pub fn lock_contention_details() -> Value {
    json!({"reason":"lock_contention","retryable":true,"retry_after_ms":500,"lookup_tool":"command_status"})
}
/// Map a raw bearer token prefix to a credential-free audience label.
pub fn audience_of(access: &str) -> Option<&'static str> {
    if access.starts_with("owner.access.") { Some("owner") }
    else if access.starts_with("agent.access.") { Some("agent") }
    else { None }
}
fn is_receipt_tool(tool: &str) -> bool {
    matches!(tool, "command_status" | "operation_get" | "operation_wait")
}

/// Attach `attachment_recovery` (when present) and canonical `reconciliation` to a wire receipt.
pub fn decorate_receipt_wire(
    value: &mut Value,
    ctx: &ReconciliationContext<'_>,
    attachment_recovery: Option<Value>,
) {
    if let Some(ar) = attachment_recovery {
        if let Some(details) = value.get_mut("error").and_then(|e| e.get_mut("details")).and_then(Value::as_object_mut) {
            details.insert("attachment_recovery".into(), ar.clone());
        }
        value["attachment_recovery"] = ar;
    }
    value["reconciliation"] = for_receipt(value, ctx);
}

fn for_receipt(value: &Value, ctx: &ReconciliationContext<'_>) -> Value {
    let (is_error, code) = (value.get("error").is_some(), value["error"]["code"].as_str());
    build_inner(value, None, is_error, code, ctx)
}

/// Splice canonical `reconciliation` into a raw succeeded receipt JSON string within `max_bytes`.
pub fn splice_raw_receipt(mut raw: String, ctx: &ReconciliationContext<'_>, max_bytes: usize) -> String {
    if !raw.ends_with('}') || raw.contains("\"reconciliation\":") { return raw; }
    let rec = for_receipt(&json!({"command_outcome": "succeeded"}), ctx);
    let suffix = format!(",\"reconciliation\":{rec}}}");
    if raw.len() - 1 + suffix.len() <= max_bytes {
        raw.pop();
        raw.push_str(&suffix);
    }
    raw
}

/// Attach canonical `reconciliation` to an HTTP error body in place.
pub fn attach_http_error(body: &mut Value, code: &str, ctx: &ReconciliationContext<'_>) {
    body["reconciliation"] = build_inner(body, None, true, Some(code), ctx);
}

pub(super) fn attach_for_mcp(data: &mut Value, hint: &CallHint<'_>, is_error: bool, code: &str) {
    if data.get("reconciliation").is_some() { return; }
    let relevant = !is_error || !hint.read_only || is_receipt_tool(hint.tool)
        || data.get("command_id").is_some() || data.get("operation_id").is_some() || data.get("command_outcome").is_some();
    if !relevant { return; }
    let method = (!hint.tool.is_empty() && !is_receipt_tool(hint.tool)).then_some(hint.tool);
    let ctx = ReconciliationContext {
        method, project_id: safe_id(&hint.args["project_id"]),
        command_id: safe_uuid(&data["command_id"]).or_else(|| safe_uuid(&hint.args["command_id"])),
        operation_id: safe_uuid(&data["operation_id"])
            .or_else(|| (data["command_outcome"] == "accepted").then(|| safe_uuid(&data["data"]["id"])).flatten())
            .or_else(|| safe_uuid(&hint.args["operation_id"])),
        audience: Some("agent"),
    };
    data["reconciliation"] = build_inner(data, Some(hint.args), is_error, is_error.then_some(code), &ctx);
}

/// Build an explained `RECEIPT_UNAVAILABLE` JSON body with canonical `reconciliation`.
pub fn explained_receipt_with_reconciliation(
    id: &str, fault: crate::receipt::ReceiptFault, ctx: &ReconciliationContext<'_>,
) -> Value {
    let kind = ctx.method.map_or(crate::receipt::ReceiptKind::Command, crate::receipt::ReceiptKind::of_method);
    let mut body = crate::receipt::explained_receipt(id, fault, kind);
    attach_http_error(&mut body, "RECEIPT_UNAVAILABLE", ctx);
    body
}

/// Build an error JSON body with lock-contention details (when applicable) and `reconciliation`.
pub fn addressed_error_json(
    code: &str, sqlstate: Option<&str>, ctx: &ReconciliationContext<'_>,
) -> Value {
    let details = if is_lock_contention(sqlstate) { lock_contention_details() } else { json!({}) };
    let mut body = json!({"error": {"code": code, "details": details}});
    attach_http_error(&mut body, code, ctx);
    body
}

/// Build a bounded HTTP `RECEIPT_UNAVAILABLE` response with canonical `reconciliation`.
pub fn explained_receipt_response_with_reconciliation(
    id: &str,
    fault: crate::receipt::ReceiptFault,
    kind: crate::receipt::ReceiptKind,
    ctx: &ReconciliationContext<'_>,
) -> Response {
    let mut body = crate::receipt::explained_receipt(id, fault, kind);
    attach_http_error(&mut body, "RECEIPT_UNAVAILABLE", ctx);
    let mut res = (StatusCode::CONFLICT, Json(body)).into_response();
    res.extensions_mut().insert(crate::BoundedRawOutput);
    res.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// Build a bounded HTTP `RECEIPT_UNAVAILABLE` response from a store cause with canonical `reconciliation`.
pub fn store_receipt_refusal_response(
    id: &str, cause: (&str, Option<&str>), ctx: &ReconciliationContext<'_>,
) -> Response {
    let kind = ctx.method.map_or(crate::receipt::ReceiptKind::Command, crate::receipt::ReceiptKind::of_method);
    explained_receipt_response_with_reconciliation(
        id, crate::receipt::ReceiptFault::from_cause(cause.0, cause.1), kind, ctx,
    )
}

fn build_inner(
    data: &Value, caller_args: Option<&Value>, is_error: bool, code: Option<&str>, ctx: &ReconciliationContext<'_>,
) -> Value {
    let details = &data["error"]["details"];
    let cls = classify(is_error, code, data["command_outcome"].as_str(), details, data["data"]["state"].as_str());
    let hide = matches!(cls.reason, "authority_changed" | "not_found");
    let raw_method = ctx.method.filter(|m| !m.is_empty() && !is_receipt_tool(m));
    let method = (!hide).then_some(raw_method).flatten();
    let project = (!hide).then_some(ctx.project_id).flatten().filter(|p| safe_id(&json!(p)).is_some());
    let cmd = (!hide).then(|| ctx.command_id.or_else(|| safe_uuid(&data["command_id"]))).flatten();
    let op = (!hide)
        .then(|| {
            ctx.operation_id
                .or_else(|| safe_uuid(&data["operation_id"]))
                .or_else(|| (data["command_outcome"] == "accepted").then(|| safe_uuid(&data["data"]["id"])).flatten())
        })
        .flatten();
    let next_read = select_next_read((&cls, code, details), (raw_method, method, project, cmd, op), (caller_args, data));
    let mut rec = Map::from_iter([("outcome".into(), json!(cls.outcome)), ("definitive".into(), json!(cls.definitive))]);
    for (k, v) in [("method", method), ("project_id", project), ("command_id", cmd), ("operation_id", op)] {
        if let Some(val) = v { rec.insert(k.into(), json!(val)); }
    }
    if let Some(aud) = ctx.audience.filter(|a| matches!(*a, "agent" | "owner")) {
        rec.insert("identity_scope".into(), json!({"audience": aud}));
    }
    rec.insert("next_read".into(), next_read);
    rec.insert("stop_condition".into(), json!({"stop": cls.stop, "reason": cls.reason, "action": cls.action}));
    Value::Object(rec)
}

fn classify(is_error: bool, code: Option<&str>, cmd_out: Option<&str>, details: &Value, state: Option<&str>) -> Classification {
    let code_str = code.unwrap_or_default();
    if code == Some("COMMAND_RESULT_EXPIRED") { return cls("expired", false, true, "receipt_expired", ACT_EXPIRED); }
    if is_auth_denied(code_str, details) { return cls("unavailable", false, true, "authority_changed", ACT_AUTH); }
    if code == Some("NOT_FOUND") { return cls("unavailable", false, true, "not_found", ACT_NOT_FOUND); }
    if matches!(code, Some("STORE_FENCED" | "STORE_CONTINUITY_UNPROVED")) {
        return cls("unavailable", false, false, "service_unavailable", ACT_SVC_UNAVAIL);
    }
    if code == Some("OPERATION_RESTORED") { return cls("unavailable", false, true, "receipt_unavailable", ACT_UNAVAIL); }
    if code == Some("RECEIPT_UNAVAILABLE") { return classify_receipt_unavailable(details); }
    classify_command_state(is_error, code, cmd_out, details, state)
}

fn classify_receipt_unavailable(details: &Value) -> Classification {
    if details["retryable"] == true || details["replayable"] == true {
        cls("uncertain", false, false, "reconcile_before_retry", ACT_UNCERTAIN)
    } else {
        cls("unavailable", false, true, "receipt_unavailable", ACT_UNAVAIL)
    }
}

fn classify_command_state(is_error: bool, code: Option<&str>, cmd_out: Option<&str>, details: &Value, state: Option<&str>) -> Classification {
    if code == Some("OPERATION_WAIT_BUSY") { return cls("accepted", false, false, "await_terminal", ACT_AWAIT); }
    if code == Some("OPERATION_NOT_FOUND") { return cls("uncertain", false, false, "reconcile_before_retry", ACT_OP_NOT_FOUND); }
    if code == Some("OPERATION_INTERRUPTED") { return classify_interrupted(cmd_out, details); }
    if is_uncertain_state(code, cmd_out) { return cls("uncertain", false, false, "reconcile_before_retry", ACT_UNCERTAIN); }
    if cmd_out == Some("accepted") && !is_error {
        return cls(if state == Some("queued") { "queued" } else { "accepted" }, false, false, "await_terminal", ACT_AWAIT);
    }
    if cmd_out == Some("historical") { return classify_historical(state); }
    if !is_error { cls("applied", true, true, "terminal_applied", ACT_APPLIED) } else { cls("failed", true, true, "terminal_failed", ACT_FAILED) }
}

fn classify_interrupted(cmd_out: Option<&str>, details: &Value) -> Classification {
    if matches!(cmd_out, None | Some("unknown")) { cls("uncertain", false, false, "reconcile_before_retry", ACT_UNCERTAIN) }
    else if details["recoverable"] == true { cls("failed", false, false, "reconcile_before_retry", ACT_RECOVERABLE) }
    else { cls("failed", true, true, "terminal_failed", ACT_FAILED) }
}
fn is_uncertain_state(code: Option<&str>, cmd_out: Option<&str>) -> bool {
    cmd_out == Some("unknown")
        || matches!(
            code,
            Some(
                "COMMAND_OUTCOME_UNKNOWN"
                    | "COMMAND_ADMISSION_REQUIRED"
                    | "EFFECT_REQUIRES_RECONCILIATION"
                    | "OBJECT_TRANSFER_IN_FLIGHT"
                    | "STORE_UNAVAILABLE"
                    | "CHECKLIST_UNAVAILABLE"
                    | "PROJECTION_BUSY"
                    | "MCP_SESSIONS_BUSY"
            )
        )
}
fn classify_historical(state: Option<&str>) -> Classification {
    match state {
        Some("succeeded") => cls("applied", true, true, "terminal_applied", ACT_APPLIED),
        Some("failed" | "rejected") => cls("failed", true, true, "terminal_failed", ACT_FAILED),
        _ => cls("uncertain", false, false, "reconcile_before_retry", ACT_UNCERTAIN),
    }
}
fn cls(outcome: &'static str, definitive: bool, stop: bool, reason: &'static str, action: &'static str) -> Classification {
    Classification { outcome, definitive, stop, reason, action }
}

type Ids<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>, Option<&'a str>, Option<&'a str>);

fn select_next_read(
    (cls, code, details): (&Classification, Option<&str>, &Value),
    (raw_method, method, project, cmd, op): Ids<'_>,
    (caller_args, data): (Option<&Value>, &Value),
) -> Value {
    if matches!(cls.reason, "authority_changed" | "not_found") {
        let projects = matches!(code, Some("FORBIDDEN" | "CAPABILITY_FORBIDDEN")) && raw_method.is_some_and(|m| !is_unscoped_tool(m));
        return if projects { project_list_action() } else { service_info_action() };
    }
    if cls.reason == "service_unavailable" {
        return cmd
            .map(|id| command_status_action(id, project))
            .or_else(|| op.map(|id| operation_get_action(id, project)))
            .unwrap_or_else(service_info_action);
    }
    if let Some(read) = pending_or_uncertain_read(cls, code, (project, cmd, op)) { return read; }
    let args = synthesize_args(method, project, caller_args, &data["data"]);
    let hint = CallHint { tool: method.unwrap_or_default(), read_only: false, args: &args };
    if method.is_some() { resource_read(&hint, code.unwrap_or_default(), details, data) } else { receipt_resource_read(&hint, data) }
}
fn pending_or_uncertain_read(cls: &Classification, code: Option<&str>, (project, cmd, op): (Option<&str>, Option<&str>, Option<&str>)) -> Option<Value> {
    if matches!(cls.outcome, "queued" | "accepted") {
        if code == Some("OPERATION_WAIT_BUSY") && let Some(id) = op { return Some(operation_get_action(id, project)); }
        return op.map(|id| operation_wait_action(id, project)).or_else(|| cmd.map(|id| command_status_action(id, project)));
    }
    if code == Some("OPERATION_NOT_FOUND") {
        return Some(cmd.or(op).map(|id| command_status_action(id, project)).unwrap_or_else(service_info_action));
    }
    (cls.outcome == "uncertain" || (cls.outcome == "failed" && !cls.definitive))
        .then(|| cmd.map(|id| command_status_action(id, project)).or_else(|| op.map(|id| operation_get_action(id, project))))
        .flatten()
}

fn synthesize_args(method: Option<&str>, project: Option<&str>, caller_args: Option<&Value>, payload: &Value) -> Value {
    let mut map = Map::new();
    if let Some(p) = project { map.insert("project_id".into(), json!(p)); }
    for &key in SAFE_KEYS {
        if key == "attachment_id" && method == Some("attachment_add") { continue; }
        let val = caller_args.and_then(|a| safe_id(&a[key])).or_else(|| safe_id(&payload[key]));
        if let Some(v) = val { map.insert(key.into(), json!(v)); }
    }
    if !map.contains_key("task_id") && let Some(t) = extract_task_id(method, payload) {
        map.insert("task_id".into(), json!(t));
    }
    Value::Object(map)
}

fn extract_task_id<'a>(method: Option<&str>, payload: &'a Value) -> Option<&'a str> {
    safe_id(&payload["task"]["id"]).or_else(|| safe_id(&payload["ticket"]["id"])).or_else(|| {
        let single_task = method.is_some_and(|m| m.starts_with("task_") && !m.starts_with("task_bulk_"));
        single_task.then(|| safe_id(&payload["id"])).flatten()
    })
}

fn operation_wait_action(operation_id: &str, project: Option<&str>) -> Value {
    let mut args = Map::from_iter([("operation_id".into(), json!(operation_id))]);
    if let Some(p) = project { args.insert("project_id".into(), json!(p)); }
    action("operation_wait", "read", args, "Wait once for the operation to finish, or call operation_get for a snapshot.")
}

fn service_info_action() -> Value {
    action("service_info", "read", Map::new(), "Inspect active session scope, status, and grants.")
}

const SAFE_KEYS: &[&str] = &[
    "task_id", "key", "attachment_id", "batch_id", "epic_id", "triage_id", "group_id",
    "round_id", "type_id", "intake_id", "review_request_id", "target_manifest_id", "gate", "kind",
];
const ACT_APPLIED: &str = "The write applied definitively. Stop reconciling and do not retry this command_id; omit command_id for any new write.";
const ACT_FAILED: &str = "The command failed definitively without applying. Stop reconciling this command_id; inspect target state and omit command_id for any new intent.";
const ACT_AWAIT: &str = "Wait once for the operation to settle using operation_wait or operation_get; do not schedule background polling or resubmit with changed arguments.";
const ACT_UNCERTAIN: &str = "Reconcile once with command_status or the target read before retrying. Reuse command_id only with identical arguments; omit command_id for a new intent only after confirming non-application. Do not schedule background polling.";
const ACT_RECOVERABLE: &str = "The queued operation was interrupted before execution. Inspect with command_status and reuse command_id with identical arguments to readmit; do not schedule background polling.";
const ACT_EXPIRED: &str = "The receipt body expired and cannot confirm the prior outcome. Stop checking this command_id, inspect the target resource directly, and omit command_id if a new write is still needed.";
const ACT_UNAVAIL: &str = "The receipt cannot be projected on retry. Stop retrying this command_id and inspect the target resource directly; do not schedule background polling.";
const ACT_AUTH: &str = "Current credentials do not authorize this scope or receipt. Stop retrying with this session and inspect active access with service_info or project_list.";
const ACT_NOT_FOUND: &str = "No matching receipt exists in the active scope. Stop checking this identifier and inspect accessible scope with service_info.";
const ACT_OP_NOT_FOUND: &str = "Operation handle was not found; the underlying command may already have applied. Check command_status with the original command_id before retrying, and do not resubmit a duplicate capture or write without confirming non-application.";
const ACT_SVC_UNAVAIL: &str = "Service is temporarily fenced or unverified. Do not start a duplicate write; check service_info and command_status before retrying.";

#[cfg(test)]
#[path = "reconciliation_tests.rs"]
mod tests;
