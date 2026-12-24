//! Authorization, timing and response formatting for channel-local source-capture reads.

use super::super::source::{CaptureFailure, execution::read_ticket, receipt_failure};
use super::{LiveBinding, REPLY_MARGIN, Session, SourceSelection, guidance, setup_result};
use crate::commands::{Error, known_outcome};
use checklist_client_transport::http::read_command_reply;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{io, time::Duration};
use tokio::time::Instant;
use uuid::Uuid;

pub(super) fn read_deadline(args: &Value, wait: bool, deadline: Instant) -> Option<Instant> {
    let seconds = match (wait, args.get("timeout_seconds")) {
        (false, None) => 0.0,
        (true, None) => 45.0,
        (true, Some(value)) => value.as_f64().filter(|n| (0.0..=45.0).contains(n))?,
        _ => return None,
    };
    Some(deadline.min(Instant::now() + Duration::from_secs_f64(seconds) + REPLY_MARGIN))
}

pub(super) fn read_result(command: Uuid, mut result: Value, wait: bool) -> Value {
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

pub(super) async fn fetch_command_receipt(
    session: &Session,
    cmd: Uuid,
    proj: Option<&str>,
    as_read: bool,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, Error> {
    let query: Vec<_> = proj
        .iter()
        .map(|p| ("project_id".into(), (*p).into()))
        .collect();
    let segs = ["v1", "commands", &cmd.to_string()];
    let fut = read_command_reply(session.request_with_query(reqwest::Method::GET, &segs, &query));
    if as_read {
        check.send_read(fut).await
    } else {
        check.send(fut).await
    }
}

pub(in crate::commands::mcp::channel) async fn authorize_result(
    session: &Session,
    command: Uuid,
    selection: &SourceSelection,
    mut result: Value,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    let proj = &selection.project_id;
    if !applied(command, &result["structuredContent"]) {
        read_ticket(selection, session, check).await?;
        guidance::decorate_uncertain_wait(&mut result, command, Some(proj));
        return Ok(result);
    }
    let receipt = fetch_command_receipt(session, command, Some(proj), false, check).await;
    if let Some(ok) = verified(command, proj, &result["structuredContent"]["data"], receipt)? {
        return Ok(ok);
    }
    // A receipt read can time out behind the removal fence. Keep the completed
    // result private and recheck ticket access before exposing even the handle.
    read_ticket(selection, session, check).await?;
    Ok(guidance::deferred_unavailable_result(command, Some(proj)))
}

pub(super) fn applied(cmd: Uuid, value: &Value) -> bool {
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
fn verified(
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
