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
    if let Ok(value) = &reply
        && in_flight(&value["result"]["structuredContent"], command)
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
