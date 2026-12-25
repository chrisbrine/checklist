//! When a client keeps a command ID for a replay, from the tool reply of the service.

use serde_json::Value;

/// The outcome of this write can still change or is not known.
pub fn leaves_command_open(reply: &Value) -> bool {
    let outcome = reply["result"]["structuredContent"]["command_outcome"].as_str();
    matches!(outcome, Some("accepted" | "unknown"))
}

/// The service will only repeat this answer for the same command ID, so the command need not stay
/// open. Its caller has read that the outcome is unknown or expired and may start a new command.
pub fn no_replay_settles(reply: &Value) -> bool {
    let data = &reply["result"]["structuredContent"];
    let code = data["error"]["code"].as_str();
    code == Some("COMMAND_RESULT_EXPIRED")
        || (code == Some("OPERATION_INTERRUPTED")
            && data["command_outcome"] == "unknown"
            && data["error"]["details"]["recoverable"] == false)
}
