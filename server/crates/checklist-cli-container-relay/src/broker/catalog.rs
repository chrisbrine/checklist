//! Tool discovery and read-only filtering for a broker channel.

use super::{ConversationTarget, Enrolled, Host};
use checklist_client::commands::mcp::channel::CONVERSATION_PROOF_TOOL;
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The enrolled conversations' tools, or the host's stored catalog before the first enrollment.
pub(super) fn list<H: Host>(
    host: &H,
    id: Value,
    enrolled: &BTreeMap<ConversationTarget, Enrolled<H::Session>>,
) -> Value {
    if !host.discovery_current() {
        return catalog(id, std::iter::empty(), false, host.read_only());
    }
    let stored = if enrolled.is_empty() {
        host.stored_catalog()
    } else {
        Vec::new()
    };
    let schemas = enrolled.values().map(|entry| &entry.schemas);
    catalog(
        id,
        schemas.chain([&stored]),
        host.git_capture_available(),
        host.read_only(),
    )
}

/// `service_info` and each tool of `schemas`, each name once.
fn catalog<'a>(
    id: Value,
    schemas: impl Iterator<Item = &'a Vec<Value>>,
    git: bool,
    read_only: bool,
) -> Value {
    let mut tools = BTreeMap::new();
    for tool in schemas.flatten() {
        if let Some(name) = tool["name"].as_str()
            && !matches!(name, "service_info" | CONVERSATION_PROOF_TOOL)
            && (git || name != "work_source_capture")
            && (!read_only || is_read_only_tool(tool))
        {
            tools.entry(name).or_insert(tool);
        }
    }
    let mut list = vec![json!({
        "name":"service_info",
        "description":"Read Checklist status for this container conversation.",
        "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
        "annotations":{"readOnlyHint":true,"openWorldHint":false}
    })];
    list.extend(tools.into_values().cloned());
    json!({"jsonrpc":"2.0","id":id,"result":{"tools":list}})
}

fn is_read_only_tool(tool: &Value) -> bool {
    tool["annotations"]["readOnlyHint"].as_bool() == Some(true)
        && tool["name"].as_str() != Some("work_source_capture")
}

pub(super) fn is_allowed_read_only_call(request: &Value, schemas: &[Value]) -> bool {
    let Some(name) = request["params"]["name"].as_str() else {
        return false;
    };
    name == "service_info"
        || schemas
            .iter()
            .any(|t| t["name"].as_str() == Some(name) && is_read_only_tool(t))
}
