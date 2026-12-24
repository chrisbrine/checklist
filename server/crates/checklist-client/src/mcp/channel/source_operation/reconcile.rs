//! Server-receipt reconciliation for evicted or reconnected source-capture operations.

use super::super::source::receipt_failure;
use super::{LiveBinding, Session, guidance, read, setup_result};
use crate::commands::{Error, canonical_id};
use checklist_domain::identity::identifier_valid;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::io;
use uuid::Uuid;

pub(in crate::commands::mcp::channel) struct OperationRead {
    pub(super) id: Value,
    pub(super) wait: bool,
    pub(super) cmd: Uuid,
    pub(super) proj: Option<String>,
}

pub(in crate::commands::mcp::channel) fn is_wait(req: &Value) -> bool {
    req["method"] == "tools/call" && req["params"]["name"] == "operation_wait"
}

pub(super) fn parse_operation_call(params: &Value) -> Option<(bool, Uuid)> {
    let wait = match params["name"].as_str()? {
        "operation_get" => false,
        "operation_wait" => true,
        _ => return None,
    };
    let id = canonical_id(params["arguments"]["operation_id"].as_str()?).ok()?;
    Some((wait, id))
}

pub(in crate::commands::mcp::channel) fn parse_operation_read(
    req: &Value,
) -> Option<OperationRead> {
    (req["method"] == "tools/call").then_some(())?;
    let (wait, cmd) = parse_operation_call(&req["params"])?;
    let proj = req["params"]["arguments"]["project_id"]
        .as_str()
        .filter(|s| identifier_valid(s))
        .map(str::to_owned);
    let id = req["id"].clone();
    Some(OperationRead {
        id,
        wait,
        cmd,
        proj,
    })
}

/// Reconcile a server `NOT_FOUND` / `OPERATION_NOT_FOUND` on `operation_get` or `operation_wait`
/// against `/v1/commands/{id}` for source captures evicted from local memory or reconnected.
pub(in crate::commands::mcp::channel) async fn reconcile_missing(
    session: &Session,
    op: OperationRead,
    reply: Value,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Value {
    let Some(op_nf) = missing_op_not_found(&reply) else {
        return reply;
    };
    let rec = read::fetch_command_receipt(session, op.cmd, op.proj.as_deref(), true, check).await;
    finish_reconciliation(op, op_nf, reply, rec)
}

fn missing_op_not_found(reply: &Value) -> Option<bool> {
    (reply["result"]["isError"] == true).then_some(())?;
    match reply["result"]["structuredContent"]["error"]["code"].as_str()? {
        "NOT_FOUND" => Some(false),
        "OPERATION_NOT_FOUND" => Some(true),
        _ => None,
    }
}

fn finish_reconciliation(
    op: OperationRead,
    op_nf: bool,
    reply: Value,
    rec: Result<Value, Error>,
) -> Value {
    match rec {
        Ok(body) => reconcile_ok(op, op_nf, reply, body),
        Err(e) if e.uncertain() => guidance::uncertain_reconcile_reply(op),
        Err(e @ Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => {
            guidance::source_failure_reply(op.id, e.into())
        }
        Err(_) => fallback(op, op_nf, reply),
    }
}

fn reconcile_ok(op: OperationRead, op_nf: bool, reply: Value, body: Value) -> Value {
    let method = body["reconciliation"]["method"].as_str();
    if method.is_some_and(|m| m != "source_capture_register") {
        return fallback(op, op_nf, reply);
    }
    if body["error"]["code"] == "COMMAND_RESULT_EXPIRED" {
        let fail = receipt_failure(&body, "COMMAND_RESULT_EXPIRED");
        return guidance::source_failure_reply(op.id, fail);
    }
    if read::is_receipt_unavailable(op.cmd, &body) {
        return receipt_unavailable_reply(op, &body);
    }
    let is_src =
        method == Some("source_capture_register") || body["data"]["capture_id"].is_string();
    if is_src && let Some(res) = reconciled_source_reply(&op.id, op.cmd, op.wait, &body) {
        return res;
    }
    fallback(op, op_nf, reply)
}

fn reconciled_source_reply(id: &Value, cmd: Uuid, wait: bool, body: &Value) -> Option<Value> {
    let result = if read::applied(cmd, body) || read::historical_receipt(cmd, body) {
        setup_result(body.clone())
    } else if read::terminal_refusal(cmd, body) {
        let fail = receipt_failure(body, "SOURCE_REGISTRATION_REFUSED");
        guidance::source_failure_reply(Value::Null, fail)["result"].take()
    } else {
        return None;
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": read::read_result(cmd, result, wait)}))
}

fn receipt_unavailable_reply(op: OperationRead, body: &Value) -> Value {
    if body["error"]["details"]["retryable"] == true {
        let d = guidance::deferred_unavailable_result(op.cmd, op.proj.as_deref());
        let res = read::read_result(op.cmd, d, op.wait);
        return json!({"jsonrpc": "2.0", "id": op.id, "result": res});
    }
    guidance::source_failure_reply(op.id, receipt_failure(body, "RECEIPT_UNAVAILABLE"))
}

fn fallback(op: OperationRead, op_nf: bool, reply: Value) -> Value {
    if !op_nf {
        return reply;
    }
    let fail = guidance::operation_not_found_failure(Some(op.cmd), op.proj.as_deref());
    guidance::source_failure_reply(op.id, fail)
}
