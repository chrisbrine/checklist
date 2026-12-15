use crate::Error;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, sleep_until};
use uuid::Uuid;

pub const IN_FLIGHT: &str = "OBJECT_TRANSFER_IN_FLIGHT";
const REPLY_MARGIN: Duration = Duration::from_secs(2);
const FIRST_DELAY: Duration = Duration::from_millis(50);
const MAX_DELAY: Duration = Duration::from_millis(800);

pub fn in_flight(data: &Value, command: Uuid) -> bool {
    data["command_outcome"] == "unknown"
        && data["command_id"] == json!(command)
        && data["error"]["code"] == IN_FLIGHT
}

pub struct CommitRetry {
    pub cutoff: Instant,
    delay: Duration,
}

impl CommitRetry {
    pub fn new(deadline: Instant) -> Self {
        Self {
            cutoff: deadline - REPLY_MARGIN,
            delay: FIRST_DELAY,
        }
    }

    pub async fn ready(&mut self) -> bool {
        let next = Instant::now() + self.delay;
        if next >= self.cutoff {
            return false;
        }
        sleep_until(next).await;
        self.delay = (self.delay * 2).min(MAX_DELAY);
        Instant::now() < self.cutoff
    }
}

/// Pauses before replaying a read whose stored lease could not be signed.
const READ_PAUSES: [Duration; 2] = [Duration::from_millis(250), Duration::from_secs(1)];

/// MCP tool replies that the client replays under the original command ID.
pub fn retried(params: &Value) -> bool {
    params["name"] == "attachment_read"
        || (params["name"] == "attachment_add" && params["arguments"]["staged_upload"].is_string())
}

/// The server stores an attachment lease receipt, then signs its transfer in a
/// second transaction. When only that step fails for a transient reason, it
/// reports RECEIPT_UNAVAILABLE with an unknown outcome and `replayable: true`,
/// and a replay of the same command ID signs the same stored lease again.
pub fn unavailable_projection(data: &Value, command: Uuid) -> bool {
    data["command_outcome"] == "unknown"
        && data["command_id"] == json!(command)
        && data["error"]["code"] == "RECEIPT_UNAVAILABLE"
        && data["error"]["details"]["replayable"] == true
}

/// The broker's object route reports the same unsigned stored lease as a bare
/// unavailable receipt for the command; MCP reports it as a succeeded projection.
pub fn unavailable_lease(reply: &Value, command: Uuid) -> bool {
    unavailable_projection(reply, command)
        || crate::object::unavailable_receipt_id(reply) == Some(command)
}

/// Replays a staged publication while its transfer is in flight, with backoff
/// to the deadline, or an unavailable read projection at most twice.
pub struct AttachmentRetry {
    pub cutoff: Instant,
    commit: Option<CommitRetry>,
    reads: usize,
}

impl AttachmentRetry {
    pub fn new(params: &Value, deadline: Instant) -> Self {
        if params["name"] == "attachment_read" {
            return Self::read(deadline);
        }
        let commit = CommitRetry::new(deadline);
        Self {
            cutoff: commit.cutoff,
            commit: Some(commit),
            reads: 0,
        }
    }

    /// The bounded read replay alone; brokers also use it for later range leases.
    pub fn read(deadline: Instant) -> Self {
        Self {
            cutoff: CommitRetry::new(deadline).cutoff,
            commit: None,
            reads: 0,
        }
    }

    pub fn wanted(&self, reply: &Value, command: Uuid) -> bool {
        let data = &reply["result"]["structuredContent"];
        match self.commit {
            Some(_) => in_flight(data, command),
            None => unavailable_projection(data, command),
        }
    }

    pub async fn ready(&mut self) -> bool {
        if let Some(commit) = &mut self.commit {
            return commit.ready().await;
        }
        let Some(pause) = READ_PAUSES.get(self.reads) else {
            return false;
        };
        self.reads += 1;
        let next = Instant::now() + *pause;
        if next >= self.cutoff {
            return false;
        }
        sleep_until(next).await;
        true
    }
}

pub fn proven_reply(
    reply: Result<Value, Error>,
    command: Uuid,
    recover: bool,
) -> Result<Value, Error> {
    let code = "COMMAND_ADMISSION_REQUIRED";
    match reply {
        Ok(value)
            if crate::command::known_outcome(&value["result"]["structuredContent"], command)
                .is_some() =>
        {
            Ok(value)
        }
        // The server never admitted a caller-selected ID: say how to start a new command.
        Ok(value) if recover && value["result"]["structuredContent"]["error"]["code"] == code => {
            let text = format!(
                "{code}: command {command} outcome unknown. Call command_status with this command_id or inspect the target record to check a prior attempt. For a new command, omit command_id."
            );
            let details = json!({
                "field": "command_id",
                "next_step": "Call command_status with this command_id or inspect the target record to reconcile a prior attempt; omit command_id to start a new command."
            });
            Ok(crate::mcp::tool_error_details(
                value["id"].clone(),
                code,
                &text,
                details,
                Some(command),
            ))
        }
        _ => Err(Error::Unknown(command)),
    }
}

pub fn write_reply(
    reply: Result<Value, Error>,
    command: Uuid,
    recover: bool,
) -> Result<Value, Error> {
    // Both refusals carry their command ID and say how to replay it.
    if let Ok(value) = &reply
        && (in_flight(&value["result"]["structuredContent"], command)
            || unavailable_projection(&value["result"]["structuredContent"], command))
    {
        return reply;
    }
    if recover {
        return proven_reply(reply, command, false);
    }
    match reply {
        Ok(value) if value["result"]["structuredContent"]["command_outcome"] == "unknown" => {
            Err(Error::Unknown(command))
        }
        reply => reply,
    }
}

pub fn finalize_write_reply(
    reply: Result<Value, Error>,
    command: Uuid,
    recover: bool,
) -> Result<Value, Error> {
    match reply {
        Ok(value) if is_ambiguous_write_reply(&value, command) => {
            Ok(preserve_unknown_reply(value, command))
        }
        other => write_reply(other, command, recover),
    }
}

pub fn finalize_replay_reply(reply: Result<Value, Error>, command: Uuid) -> Result<Value, Error> {
    match reply {
        Ok(value) if is_ambiguous_write_reply(&value, command) => {
            Ok(preserve_unknown_reply(value, command))
        }
        other => proven_reply(other, command, true),
    }
}

fn is_ambiguous_write_reply(value: &Value, command: Uuid) -> bool {
    let result = &value["result"];
    if result["isError"] != true {
        return false;
    }
    let data = &result["structuredContent"];
    if in_flight(data, command) || unavailable_projection(data, command) {
        return false;
    }
    let code = data["error"]["code"].as_str();
    let http_status = data["error"]["http_status"].as_u64();
    let outcome = data["command_outcome"].as_str();
    let recoverable = data["error"]["details"]["recoverable"] == true;
    // A server that states the command did not commit has settled it. Only an
    // unavailable store without that statement leaves the outcome open.
    let settled = matches!(outcome, Some("rejected" | "not_committed"));
    let unavailable = code == Some("STORE_UNAVAILABLE") || http_status == Some(503);
    (unavailable && !settled)
        || (code == Some("OPERATION_INTERRUPTED") && !(outcome == Some("rejected") && recoverable))
}

fn preserve_unknown_reply(mut value: Value, command: Uuid) -> Value {
    let cmd = command.to_string();
    if let Some(data) = value["result"]["structuredContent"].as_object_mut() {
        data.insert("command_id".into(), json!(cmd));
        data.insert("command_outcome".into(), json!("unknown"));
        data.insert("write_outcome".into(), json!("unknown"));
        data.remove("recovery");
    }
    let mut decorated = checklist_domain::error_recovery::decorate_client_reply(value, Some(&cmd));
    if decorated["result"]["structuredContent"].is_object() {
        let text = decorated["result"]["structuredContent"].to_string();
        decorated["result"]["content"] = json!([{"type": "text", "text": text}]);
    }
    decorated
}

#[cfg(test)]
mod tests;
