//! The refusals of the front end itself (CL-820): the time of a call ended, or its broker
//! connection was lost.

use checklist_client::commands::mcp::{
    channel::requested_write_id, rpc_error, tool_error, unknown_outcome,
};
use serde_json::Value;
use std::io;

pub(super) fn timed_out(request: &Value) -> Value {
    if let Some(command) = requested_write_id(request) {
        return unknown_outcome(request["id"].clone(), command);
    }
    unsent(
        request,
        "Checklist did not send this call before its time ended. Send it again.",
    )
}

pub(super) fn unavailable(request: &Value, error: &io::Error) -> Value {
    eprintln!("Checklist broker connection ended: {error}");
    // A read may have been sent. A write waits for an acknowledgment, and then its outcome is unknown.
    unsent(
        request,
        "Checklist lost its broker connection during this call and sent no write for it. Send it again.",
    )
}

fn unsent(request: &Value, text: &str) -> Value {
    let (id, code) = (request["id"].clone(), "CHECKLIST_UNAVAILABLE");
    let text = format!("{code}: {text}");
    if request["method"] == "tools/call" {
        tool_error(id, code, &text, None)
    } else {
        rpc_error(id, -32000, &text)
    }
}

#[cfg(test)]
#[path = "unsent_tests.rs"]
mod tests;
