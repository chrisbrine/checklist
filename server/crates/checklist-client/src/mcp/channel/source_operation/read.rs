//! Request timing and response formatting for channel-local source-capture reads.

use super::REPLY_MARGIN;
use serde_json::{Value, json};
use std::time::Duration;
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
