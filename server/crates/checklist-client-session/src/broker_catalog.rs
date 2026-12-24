//! Shared MCP broker catalog hygiene, frame encoding, and lazy-host `tool_index` (CL-685, CL-723).

use checklist_client_transport::{
    FRAME_BYTES,
    mcp::{
        listing::{self, Announced, Listing, attach_to_result},
        tool_error,
    },
};
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, io, sync::Mutex};
use uuid::Uuid;

/// Wire name of the challenge-response conversation proof tool used only on
/// Mac `Mode::Pending` and `Mode::Shared` channels.
pub const CONVERSATION_PROOF_TOOL: &str = "checklist_conversation_proof";

/// Pre-serialized `service_info` declaration emitted first by container brokers.
const CONTAINER_SERVICE_INFO_JSON: &[u8] = br#"{"annotations":{"openWorldHint":false,"readOnlyHint":true},"description":"Work: Read Checklist status, session resolution, skill diagnostics and live tool-set index for this container conversation.","inputSchema":{"additionalProperties":false,"properties":{},"type":"object"},"name":"service_info"}"#;

const MAC_PRE_AUTH_SERVICE_INFO: &str = "Work: Read Checklist status and connect this active Mac conversation to load its authorized MCP tools.";
const LIST_FRAME_INITIAL_CAP_LIMIT: usize = 512 * 1024;
const SETS: [(&str, &str); 4] = [
    (
        "Work",
        "routine ticket reads, claims, checkpoints, notes, attachments, operations",
    ),
    (
        "Coordination",
        "Triages, batches, transitions, handoffs, waits",
    ),
    (
        "Review",
        "independent review context, evidence, verdicts, findings",
    ),
    (
        "Admin",
        "project settings, rules, taxonomy, storage, backups, imports, media",
    ),
];

/// Validate the origin handshake frame received from a Mac local provider shim.
pub fn check_origin_hello(hello: &Value, expected_origin: &str) -> io::Result<()> {
    if *hello != json!({"origin": expected_origin}) {
        return Err(io::Error::other("Mac provider origin changed"));
    }
    Ok(())
}

/// Build the `NO_SESSION_ID` tool error when a Mac conversation cannot be verified.
pub fn no_mac_session_error(id: Value) -> Value {
    tool_error(
        id,
        "NO_SESSION_ID",
        "Checklist could not verify this Mac conversation. Use an active turn in the approved workspace. Codex needs host thread metadata and an open rollout. Gemini needs one open conversation database.",
        None,
    )
}

/// Whether `tool` is safe to expose on a read-only CLI channel.
pub fn is_read_only_tool(tool: &Value) -> bool {
    tool["annotations"]["readOnlyHint"].as_bool() == Some(true)
        && tool["name"].as_str() != Some("work_source_capture")
}

/// Filter a merged broker catalog to strip `service_info`, challenge-proof tools,
/// unavailable git source capture, and non-read-only tools on read-only channels.
pub fn filter_listed_tools<'a>(
    current: BTreeMap<&'a str, &'a Value>,
    git: bool,
    read_only: bool,
) -> BTreeMap<&'a str, &'a Value> {
    current
        .into_iter()
        .filter(|(name, tool)| {
            !matches!(*name, "service_info" | CONVERSATION_PROOF_TOOL)
                && (git || *name != "work_source_capture")
                && (!read_only || is_read_only_tool(tool))
        })
        .collect()
}

/// Encode a container broker `tools/list` JSON-line frame directly from borrowed values.
pub fn encode_list_frame(id: &Value, tools: &BTreeMap<&str, &Value>) -> io::Result<Vec<u8>> {
    let capacity = 256usize
        .saturating_add(tools.len().saturating_mul(1600))
        .min(LIST_FRAME_INITIAL_CAP_LIMIT)
        .min(FRAME_BYTES);
    let mut frame = Vec::with_capacity(capacity);
    frame.extend_from_slice(br#"{"id":"#);
    write_json(&mut frame, id)?;
    frame.extend_from_slice(br#","jsonrpc":"2.0","result":{"tools":["#);
    frame.extend_from_slice(CONTAINER_SERVICE_INFO_JSON);
    for tool in tools.values() {
        frame.push(b',');
        write_json(&mut frame, tool)?;
    }
    frame.extend_from_slice(b"]}}");
    if frame.len() > FRAME_BYTES {
        return Err(io::Error::other("Checklist JSON frame exceeds the limit"));
    }
    frame.push(b'\n');
    Ok(frame)
}

/// Attach a live `tool_index` to a container broker `service_info` reply where
/// `service_info` is implicitly prepended ahead of `listed`.
pub fn attach_tool_index_map(reply: &mut Value, listed: &BTreeMap<&str, &Value>) {
    let items = listed.iter().map(|(&name, &tool)| (name, tool));
    attach_to_result(reply, "tool_index", build_tool_index(items, true));
}

/// Attach a live `tool_index` to a Mac local broker `service_info` reply from its
/// full sanitized tool list.
fn attach_tool_index_slice(reply: &mut Value, tools: &[Value]) {
    let items = tools
        .iter()
        .filter_map(|tool| Some((tool["name"].as_str()?, tool)));
    attach_to_result(reply, "tool_index", build_tool_index(items, false));
}

/// Shared error returned when Mac conversation proof or local broker state is unavailable.
pub fn mac_unavailable() -> io::Error {
    io::Error::other("Mac conversation proof or broker unavailable")
}

/// Read the sanitized cached Mac workspace catalog or pre-auth `service_info` fallback.
pub fn read_cached_tools(
    catalogs: &Mutex<BTreeMap<String, Vec<Value>>>,
    workspace_id: &str,
) -> io::Result<Vec<Value>> {
    let stored = catalogs.lock().map_err(|_| mac_unavailable())?;
    Ok(stored_or_fallback(stored.get(workspace_id)))
}

/// Update the cached Mac workspace catalog under the shared mutex.
pub fn cache_workspace_tools(
    catalogs: &Mutex<BTreeMap<String, Vec<Value>>>,
    workspace_id: String,
    tools: Vec<Value>,
) -> io::Result<()> {
    catalogs
        .lock()
        .map_err(|_| mac_unavailable())?
        .insert(workspace_id, tools);
    Ok(())
}

/// Return a sanitized stored Mac workspace catalog or the pre-auth `service_info` fallback.
fn stored_or_fallback(stored: Option<&Vec<Value>>) -> Vec<Value> {
    stored
        .map(|tools| sanitize_tools(tools.clone()))
        .filter(|tools| !tools.is_empty())
        .unwrap_or_else(|| vec![fallback_service_info()])
}

/// Strip `checklist_conversation_proof` from a local broker catalog and guarantee
/// `service_info` is present.
pub fn sanitize_tools(mut tools: Vec<Value>) -> Vec<Value> {
    tools.retain(|tool| tool["name"].as_str() != Some(CONVERSATION_PROOF_TOOL));
    if !tools.iter().any(|tool| tool["name"] == "service_info") {
        tools.insert(0, fallback_service_info());
    }
    tools
}

/// Compute a drift fingerprint listing for a single local broker catalog.
fn listing_for(tools: &[Value]) -> Listing {
    let entries: BTreeMap<&str, &Value> = tools
        .iter()
        .filter_map(|tool| Some((tool["name"].as_str()?, tool)))
        .filter(|(name, _)| !matches!(*name, "service_info" | CONVERSATION_PROOF_TOOL))
        .collect();
    listing::listing(&entries)
}

/// Compute a channel-wide drift fingerprint listing across active local broker catalogs.
fn channel_listing<'a>(catalogs: impl IntoIterator<Item = &'a [Value]>) -> Listing {
    let filtered = filter_listed_tools(listing::current(catalogs), true, false);
    listing::listing(&filtered)
}

/// Record a `tools/list` response in `announced` and return the JSON-RPC reply.
pub fn record_listed(
    announced: &mut Announced,
    id: &Value,
    active_pin: Option<Uuid>,
    tools: &[Value],
) -> Value {
    let listed = listing_for(tools);
    match active_pin {
        Some(pin) => announced.listed(id, &[None, Some(pin)], &listed),
        None => announced.listed(id, &[None], &listed),
    }
    json!({"jsonrpc": "2.0", "id": id, "result": {"tools": tools}})
}

/// Attach drift guidance, `tool_index` (for `service_info`), and change marks to a
/// continuing Mac local broker reply.
pub fn decorate_local_reply(
    announced: &mut Announced,
    reply: &mut Value,
    pin_id: Uuid,
    (enrolling, service_info): (bool, bool),
    tools: &[Value],
) {
    if service_info {
        announced.guide(reply, pin_id, |_| listing_for(tools));
        attach_tool_index_slice(reply, tools);
    }
    announced.mark(reply, (Some(pin_id), enrolling), |_| listing_for(tools));
}

/// Forget a revoked Mac local session and mark the channel reply if the catalog changed.
pub fn mark_revoked_reply<'a>(
    announced: &mut Announced,
    reply: &mut Value,
    pin_id: Uuid,
    remaining: impl IntoIterator<Item = &'a [Value]>,
) {
    announced.forget(pin_id);
    let listing = channel_listing(remaining);
    announced.mark(reply, (None, true), |_| listing);
}

fn build_tool_index<'a>(
    items: impl IntoIterator<Item = (&'a str, &'a Value)>,
    implicit_service_info: bool,
) -> Value {
    let mut grouped: BTreeMap<&'static str, Vec<&str>> =
        SETS.iter().map(|(label, _)| (*label, Vec::new())).collect();
    let mut other = Vec::new();
    let mut total = usize::from(implicit_service_info);
    let mut read_only_count = usize::from(implicit_service_info);
    if implicit_service_info {
        grouped.get_mut("Work").unwrap().push("service_info");
    }

    for (name, tool) in items {
        total += 1;
        if is_read_only_tool(tool) {
            read_only_count += 1;
        }
        match classify_tool(name, tool["description"].as_str())
            .and_then(|label| grouped.get_mut(label))
        {
            Some(bucket) => bucket.push(name),
            None => other.push(name),
        }
    }

    let mut counts: Map<String, Value> = SETS
        .iter()
        .map(|(label, _)| ((*label).into(), json!(grouped[label].len())))
        .collect();
    let mut sets: Map<String, Value> = SETS
        .iter()
        .map(|(label, _)| ((*label).into(), json!(grouped[label])))
        .collect();
    if !other.is_empty() {
        counts.insert("Other".into(), json!(other.len()));
        sets.insert("Other".into(), json!(other));
    }
    let guide: Map<String, Value> = SETS
        .iter()
        .map(|(label, summary)| ((*label).into(), json!(summary)))
        .collect();
    json!({
        "authoritative": "tools/list",
        "total": total,
        "read_only_count": read_only_count,
        "counts": counts,
        "sets": sets,
        "sets_guide": guide,
    })
}

fn classify_tool(name: &str, description: Option<&str>) -> Option<&'static str> {
    if name == "service_info" {
        return Some("Work");
    }
    let text = description?;
    SETS.iter().map(|(label, _)| *label).find(|label| {
        text.strip_prefix(label)
            .is_some_and(|rest| rest.starts_with(": "))
    })
}

fn fallback_service_info() -> Value {
    json!({
        "name": "service_info",
        "description": MAC_PRE_AUTH_SERVICE_INFO,
        "inputSchema": {"type": "object", "properties": {}, "additionalProperties": false},
        "annotations": {"readOnlyHint": true, "openWorldHint": false}
    })
}

fn write_json(frame: &mut Vec<u8>, value: &Value) -> io::Result<()> {
    serde_json::to_writer(frame, value).map_err(|_| io::Error::other("invalid Checklist JSON"))
}

#[cfg(test)]
mod tests;
