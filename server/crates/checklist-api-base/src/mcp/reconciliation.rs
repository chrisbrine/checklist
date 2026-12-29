//! Canonical bounded write reconciliation and lock-contention metadata (CL-661, CL-512).

mod classification;
mod next_read;
#[cfg(test)]
mod tests;

use super::recovery::{
    CallHint,
    targets::{safe_id, safe_uuid},
};
use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use classification::classify;
use next_read::select_next_read;
use serde_json::{Map, Value, json};

#[derive(Clone, Debug, Default)]
pub struct ReconciliationContext<'a> {
    pub method: Option<&'a str>,
    pub project_id: Option<&'a str>,
    pub command_id: Option<&'a str>,
    pub operation_id: Option<&'a str>,
    pub audience: Option<&'a str>,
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
    if checklist_store_core::is_owner_token(access) {
        Some("owner")
    } else if access.starts_with("agent.access.") {
        Some("agent")
    } else {
        None
    }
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
        if let Some(details) = value
            .get_mut("error")
            .and_then(|e| e.get_mut("details"))
            .and_then(Value::as_object_mut)
        {
            details.insert("attachment_recovery".into(), ar.clone());
        }
        value["attachment_recovery"] = ar;
    }
    value["reconciliation"] = for_receipt(value, ctx);
}

fn for_receipt(value: &Value, ctx: &ReconciliationContext<'_>) -> Value {
    let (is_error, code) = (
        value.get("error").is_some(),
        value["error"]["code"].as_str(),
    );
    build_inner(value, None, is_error, code, ctx)
}

/// Splice canonical `reconciliation` into a raw succeeded receipt JSON string within `max_bytes`.
pub fn splice_raw_receipt(
    mut raw: String,
    ctx: &ReconciliationContext<'_>,
    max_bytes: usize,
) -> String {
    if !raw.ends_with('}') || super::has_top_level_json_key(&raw, "reconciliation") {
        return raw;
    }
    let rec = for_receipt(&json!({"command_outcome": "succeeded"}), ctx);
    let prefix = if super::is_empty_json_object(&raw) {
        ""
    } else {
        ","
    };
    let suffix = format!("{prefix}\"reconciliation\":{rec}}}");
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
    if data.get("reconciliation").is_some() {
        return;
    }
    let relevant = !is_error
        || !hint.read_only
        || is_receipt_tool(hint.tool)
        || data.get("command_id").is_some()
        || data.get("operation_id").is_some()
        || data.get("command_outcome").is_some();
    if !relevant {
        return;
    }
    let method = (!hint.tool.is_empty() && !is_receipt_tool(hint.tool)).then_some(hint.tool);
    let ctx = ReconciliationContext {
        method,
        project_id: safe_id(&hint.args["project_id"]),
        command_id: safe_uuid(&data["command_id"]).or_else(|| safe_uuid(&hint.args["command_id"])),
        operation_id: receipt_operation_id(data).or_else(|| safe_uuid(&hint.args["operation_id"])),
        audience: Some("agent"),
    };
    data["reconciliation"] = build_inner(
        data,
        Some(hint.args),
        is_error,
        is_error.then_some(code),
        &ctx,
    );
}

/// Build an explained `RECEIPT_UNAVAILABLE` JSON body with canonical `reconciliation`.
pub fn explained_receipt_with_reconciliation(
    id: &str,
    fault: crate::receipt::ReceiptFault,
    ctx: &ReconciliationContext<'_>,
) -> Value {
    let kind = ctx.method.map_or(
        crate::receipt::ReceiptKind::Command,
        crate::receipt::ReceiptKind::of_method,
    );
    let mut body = crate::receipt::explained_receipt(id, fault, kind);
    attach_http_error(&mut body, "RECEIPT_UNAVAILABLE", ctx);
    body
}

/// Build an error JSON body with lock-contention details (when applicable) and `reconciliation`.
pub fn addressed_error_json(
    code: &str,
    sqlstate: Option<&str>,
    ctx: &ReconciliationContext<'_>,
) -> Value {
    let details = if is_lock_contention(sqlstate) {
        lock_contention_details()
    } else {
        json!({})
    };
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
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res
}

/// Build a bounded HTTP `RECEIPT_UNAVAILABLE` response from a store cause with canonical `reconciliation`.
pub fn store_receipt_refusal_response(
    id: &str,
    cause: (&str, Option<&str>),
    ctx: &ReconciliationContext<'_>,
) -> Response {
    let kind = ctx.method.map_or(
        crate::receipt::ReceiptKind::Command,
        crate::receipt::ReceiptKind::of_method,
    );
    explained_receipt_response_with_reconciliation(
        id,
        crate::receipt::ReceiptFault::from_cause(cause.0, cause.1),
        kind,
        ctx,
    )
}

fn receipt_operation_id(data: &Value) -> Option<&str> {
    safe_uuid(&data["operation_id"]).or_else(|| {
        (data["command_outcome"] == "accepted")
            .then(|| safe_uuid(&data["data"]["id"]))
            .flatten()
    })
}

fn build_inner(
    data: &Value,
    caller_args: Option<&Value>,
    is_error: bool,
    code: Option<&str>,
    ctx: &ReconciliationContext<'_>,
) -> Value {
    let details = &data["error"]["details"];
    let cls = classify(
        is_error,
        code,
        data["command_outcome"].as_str(),
        details,
        data["data"]["state"].as_str(),
    );
    let hide = matches!(cls.reason, "authority_changed" | "not_found");
    let raw_method = ctx.method.filter(|m| !m.is_empty() && !is_receipt_tool(m));
    let method = (!hide).then_some(raw_method).flatten();
    let project = (!hide)
        .then_some(ctx.project_id)
        .flatten()
        .filter(|p| safe_id(&json!(p)).is_some());
    let cmd = (!hide)
        .then(|| ctx.command_id.or_else(|| safe_uuid(&data["command_id"])))
        .flatten();
    let op = (!hide)
        .then(|| ctx.operation_id.or_else(|| receipt_operation_id(data)))
        .flatten();
    let next_read = select_next_read(
        (&cls, code, details),
        (raw_method, method, project, cmd, op),
        (caller_args, data),
    );
    let mut rec = Map::from_iter([
        ("outcome".into(), json!(cls.outcome)),
        ("definitive".into(), json!(cls.definitive)),
    ]);
    for (k, v) in [
        ("method", method),
        ("project_id", project),
        ("command_id", cmd),
        ("operation_id", op),
    ] {
        if let Some(val) = v {
            rec.insert(k.into(), json!(val));
        }
    }
    if let Some(aud) = ctx.audience.filter(|a| matches!(*a, "agent" | "owner")) {
        rec.insert("identity_scope".into(), json!({"audience": aud}));
    }
    rec.insert("next_read".into(), next_read);
    rec.insert(
        "stop_condition".into(),
        json!({"stop": cls.stop, "reason": cls.reason, "action": cls.action}),
    );
    Value::Object(rec)
}
