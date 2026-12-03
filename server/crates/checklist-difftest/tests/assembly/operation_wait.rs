use super::{Assembly, Credentials, StatusCode, Value};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

pub const ROUTE: &str = "/v1/operations/{operation_id}/wait";

pub fn error_code(reply: &Value) -> &str {
    reply["error"]["code"].as_str().unwrap_or("no error code")
}

pub(super) fn no_error_code() -> ! {
    panic!("{ROUTE}: no error code")
}

impl Assembly {
    pub async fn wait_for_terminal(
        &self,
        caller: &Credentials,
        project: Option<&str>,
        accepted: &Value,
    ) -> Value {
        let operation = accepted["operation_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{ROUTE}: {}", error_code(accepted)));
        let command = accepted["command_id"]
            .as_str()
            .unwrap_or_else(|| panic!("{ROUTE}: {}", error_code(accepted)));
        wait_for_terminal_reply(command, operation, || {
            self.wait_operation(caller, operation, project, "5")
        })
        .await
    }
}

pub(crate) async fn wait_for_terminal_reply<Reply: Future<Output = (StatusCode, Value)>>(
    command: &str,
    operation: &str,
    mut observe: impl FnMut() -> Reply,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    while Instant::now() < deadline {
        let (status, reply) = timeout_at(deadline, observe())
            .await
            .unwrap_or_else(|_| no_error_code());
        // Tokio can poll a ready response before an elapsed timer.
        if Instant::now() >= deadline {
            break;
        }
        // Hydrating a purged result returns an HTTP error without a receipt.
        if status == StatusCode::GONE && error_code(&reply) == "COMMAND_RESULT_EXPIRED" {
            return reply;
        }
        assert!(
            reply["command_id"].as_str() == Some(command)
                && reply["operation_id"].as_str() == Some(operation),
            "{ROUTE}: {}",
            error_code(&reply)
        );
        if reply["wait"]["finished"] == true {
            return reply;
        }
        assert!(
            status == StatusCode::OK && is_pending(&reply, operation),
            "{ROUTE}: {}",
            error_code(&reply)
        );
    }
    no_error_code()
}

fn is_pending(reply: &Value, operation: &str) -> bool {
    let data = &reply["data"];
    reply["wait"]["finished"] == false
        && matches!(data["state"].as_str(), Some("queued" | "running"))
        && matches!(
            reply["command_outcome"].as_str(),
            Some("accepted" | "unknown")
        )
        && data["id"].as_str() == Some(operation)
        && matches!(data["revision"].as_i64(), Some(1..))
        && data.get("waiting_reason").is_none_or(Value::is_string)
        && reply.get("error").is_none()
}
