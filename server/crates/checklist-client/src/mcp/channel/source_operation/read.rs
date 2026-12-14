//! Authorization, timing and response formatting for channel-local source-capture reads.

use super::super::source::{CaptureFailure, execution::read_ticket, receipt_failure, refusal};
use super::{LiveBinding, REPLY_MARGIN, Session, SourceSelection, setup_result};
use crate::commands::{Error, known_outcome};
use checklist_client_transport::http::read_command_reply;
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
        set_finished_state(data, error);
    }
    if wait {
        data["wait"] = json!({"finished":finished});
    }
    result["content"][0]["text"] = json!(data.to_string());
    result
}

fn set_finished_state(data: &mut Value, error: bool) {
    let state = match data["command_outcome"].as_str() {
        Some("unknown") => "unknown",
        _ if error => "failed",
        _ => "succeeded",
    };
    data["state"] = json!(state);
}

pub(in crate::commands::mcp::channel) async fn authorize_result(
    session: &Session,
    command: Uuid,
    selection: &SourceSelection,
    result: Value,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> Result<Value, CaptureFailure> {
    if !applied(command, &result["structuredContent"]) {
        read_ticket(selection, session, check).await?;
        return Ok(result);
    }
    let query = [("project_id".into(), selection.project_id.clone())];
    let request = session.request_with_query(
        reqwest::Method::GET,
        &["v1", "commands", &command.to_string()],
        &query,
    );
    let receipt = check.send(read_command_reply(request)).await;
    if verified(command, &result["structuredContent"]["data"], receipt)? {
        return Ok(result);
    }
    // A receipt read can time out behind the removal fence. Keep the completed
    // result private and recheck ticket access before exposing even the handle.
    read_ticket(selection, session, check).await?;
    Ok(setup_result(json!({
        "command_id":command,"operation_id":command,"command_outcome":"accepted",
        "state":"running","waiting_reason":"receipt_unavailable",
    })))
}

fn applied(command: Uuid, value: &Value) -> bool {
    matches!(
        known_outcome(value, command),
        Some("succeeded" | "committed")
    )
}

// Only a transient lookup failure can defer verification. Never expose
// stored evidence on a denial, a missing command or a changed receipt.
fn verified(
    command: Uuid,
    data: &Value,
    receipt: Result<Value, Error>,
) -> Result<bool, CaptureFailure> {
    match receipt {
        Ok(reply) if applied(command, &reply) && &reply["data"] == data => Ok(true),
        Ok(reply)
            if reply["error"]["code"] == "RECEIPT_UNAVAILABLE"
                && reply["command_id"] == command.to_string() =>
        {
            if reply["error"]["details"]["retryable"] == true {
                Ok(false)
            } else {
                Err(receipt_failure(&reply, "RECEIPT_UNAVAILABLE"))
            }
        }
        Err(error) if error.uncertain() => Ok(false),
        Err(
            error @ Error::Http(reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN),
        ) => Err(error.into()),
        _ => Err(refusal("OPERATION_NOT_FOUND")),
    }
}
