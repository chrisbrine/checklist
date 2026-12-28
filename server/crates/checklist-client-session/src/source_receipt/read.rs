//! Verify server receipts and format operation read results.

use super::{guidance, setup_result};
use checklist_client_transport::{
    Error,
    command::known_outcome,
    source::failure::{CaptureFailure, receipt_failure},
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

pub fn read_result(command: Uuid, mut result: Value, wait: bool) -> Value {
    let error = result["isError"] == true;
    let data = &mut result["structuredContent"];
    let finished = data["command_outcome"] != "accepted";
    data["command_id"] = json!(command);
    data["operation_id"] = json!(command);
    if finished {
        data["state"] = json!(finished_state(data, error));
    }
    if wait {
        data["wait"] = json!({"finished": finished});
    }
    result["content"][0]["text"] = json!(data.to_string());
    result
}

fn finished_state(data: &Value, error: bool) -> &'static str {
    match data["command_outcome"].as_str() {
        Some("unknown") => "unknown",
        Some("historical") => match data["data"]["state"].as_str() {
            Some("succeeded") => "succeeded",
            Some("failed" | "rejected") => "failed",
            _ => "unknown",
        },
        _ if error => "failed",
        _ => "succeeded",
    }
}

pub fn applied(cmd: Uuid, value: &Value) -> bool {
    matches!(known_outcome(value, cmd), Some("succeeded" | "committed"))
}

pub(super) fn historical_receipt(cmd: Uuid, value: &Value) -> bool {
    value["command_id"] == cmd.to_string() && value["command_outcome"] == "historical"
}

pub(super) fn is_receipt_unavailable(cmd: Uuid, value: &Value) -> bool {
    value["error"]["code"] == "RECEIPT_UNAVAILABLE" && value["command_id"] == cmd.to_string()
}

pub(super) fn terminal_refusal(cmd: Uuid, value: &Value) -> bool {
    matches!(known_outcome(value, cmd), Some("failed" | "rejected"))
}

// Honor any live-authorized applied server receipt without leaking unverified
// local cache data on a denial, a missing command, or a data mismatch.
pub fn verified(
    cmd: Uuid,
    proj: &str,
    data: &Value,
    rec: Result<Value, Error>,
) -> Result<Option<Value>, CaptureFailure> {
    match rec {
        Ok(reply) => verified_reply(cmd, proj, data, reply),
        Err(e) if e.uncertain() => Ok(None),
        Err(e @ Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => Err(e.into()),
        Err(_) => Err(guidance::operation_not_found_failure(Some(cmd), Some(proj))),
    }
}

fn verified_reply(
    cmd: Uuid,
    proj: &str,
    data: &Value,
    mut reply: Value,
) -> Result<Option<Value>, CaptureFailure> {
    if applied(cmd, &reply) || historical_receipt(cmd, &reply) {
        if applied(cmd, &reply) {
            preserve_matching_warnings(&mut reply["data"], data);
        }
        return Ok(Some(setup_result(reply)));
    }
    if is_receipt_unavailable(cmd, &reply) {
        return (reply["error"]["details"]["retryable"] == true)
            .then_some(None)
            .ok_or_else(|| receipt_failure(&reply, "RECEIPT_UNAVAILABLE"));
    }
    if reply["error"]["code"] == "COMMAND_RESULT_EXPIRED" {
        return Err(receipt_failure(&reply, "COMMAND_RESULT_EXPIRED"));
    }
    if terminal_refusal(cmd, &reply) {
        return Err(receipt_failure(&reply, "SOURCE_REGISTRATION_REFUSED"));
    }
    Err(guidance::operation_not_found_failure(Some(cmd), Some(proj)))
}

fn preserve_matching_warnings(server_data: &mut Value, cached_data: &Value) {
    let has_items = |w: &&Value| w.as_array().is_some_and(|i| !i.is_empty());
    let Some(warnings) = cached_data.get("warnings").filter(has_items) else {
        return;
    };
    let (Some(srv), Some(cached)) = (server_data.as_object_mut(), cached_data.as_object()) else {
        return;
    };
    if !srv.contains_key("warnings")
        && srv.len() + 1 == cached.len()
        && srv.iter().all(|(k, v)| cached.get(k) == Some(v))
    {
        srv.insert("warnings".into(), warnings.clone());
    }
}
