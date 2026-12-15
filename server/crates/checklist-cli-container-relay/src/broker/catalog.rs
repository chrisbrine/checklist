//! Tool discovery and read-only filtering for a broker channel.

use super::{ConversationTarget, Enrolled, Host, Tools};
use checklist_client::commands::mcp::channel::CONVERSATION_PROOF_TOOL;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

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
        Tools::default()
    };
    let unique = unique_schema_slices(enrolled);
    catalog(
        id,
        unique
            .into_iter()
            .chain([stored.shared.as_ref(), &stored.host]),
        host.git_capture_available(),
        host.read_only(),
    )
}

/// Each shared catalog once, however many enrolled conversations hold it, and the
/// tools that the host added for each conversation.
fn unique_schema_slices<S>(enrolled: &BTreeMap<ConversationTarget, Enrolled<S>>) -> Vec<&[Value]> {
    let mut seen = Vec::new();
    let mut unique = Vec::new();
    for Enrolled { tools, .. } in enrolled.values() {
        let address = Arc::as_ptr(&tools.shared);
        if !seen.contains(&address) {
            seen.push(address);
            unique.push(tools.shared.as_ref());
        }
        unique.push(tools.host.as_slice());
    }
    unique
}

/// `service_info` and each tool of `schemas`, each name once.
fn catalog<'a>(
    id: Value,
    schemas: impl Iterator<Item = &'a [Value]>,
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

pub(super) fn is_allowed_read_only_call(request: &Value, tools: &Tools) -> bool {
    let Some(name) = request["params"]["name"].as_str() else {
        return false;
    };
    name == "service_info"
        || tools
            .iter()
            .any(|t| t["name"].as_str() == Some(name) && is_read_only_tool(t))
}
