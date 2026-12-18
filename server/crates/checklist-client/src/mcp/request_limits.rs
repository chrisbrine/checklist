use super::{COMMAND_ADMISSION, COMMAND_ID, http::request_body};
use crate::commands::{Error as ClientError, MAX_COMMAND_ADMISSION_BYTES};
use serde_json::{Value, json};
use uuid::Uuid;

pub use checklist_domain::json_input::mcp::{
    MAX_MCP_REQUEST_BYTES, MCP_JSON_NODE_BYTES, MESSAGE_MCP_REQUEST_BYTES,
    ORDINARY_MCP_DECODE_BYTES, ORDINARY_MCP_REQUEST_BYTES, decode_mcp_request,
};

pub(super) fn check_asset_forward_size(
    request: &Value,
    arguments: Value,
) -> Result<(), ClientError> {
    let mut params = request["params"].clone();
    let uuid = Uuid::nil().to_string();
    params["arguments"] = arguments;
    // The server can place the ID in the arguments or in metadata. Backslashes
    // give the largest JSON encoding of the permitted admission proof bytes.
    params["arguments"]["command_id"] = json!(uuid);
    params["_meta"][COMMAND_ID] = json!(uuid);
    params["_meta"][COMMAND_ADMISSION] = json!("\\".repeat(MAX_COMMAND_ADMISSION_BYTES));
    let body = request_body(&request["id"], "tools/call", &params)?;
    let invalid = |_| ClientError::Invalid("Checklist JSON request exceeds the limit");
    let bytes = serde_json::to_vec(&body).map_err(invalid)?;
    decode_mcp_request(&bytes).map(drop).map_err(invalid)
}

#[cfg(test)]
#[path = "request_limits_tests.rs"]
mod tests;
