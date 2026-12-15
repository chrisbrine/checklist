//! Tool discovery, list change marks and read-only filtering for a broker channel.

use super::{ConversationTarget, Enrolled, Host, REQUEST_CANCELLED, Tools};
use checklist_client::commands::mcp::CATALOG_CHANGED;
use checklist_client::commands::mcp::channel::{BrokerReply, CONVERSATION_PROOF_TOOL};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Arc,
};

type Enrollments<S> = BTreeMap<ConversationTarget, Enrolled<S>>;

/// A fingerprint of each listed tool's definition by name (CL-568): a schema-only
/// change keeps the names but changes a fingerprint.
type Listing = BTreeMap<String, u64>;

/// The `service_info` guidance when the client's own tool list is older than the
/// tools that the channel offers now.
const STALE_GUIDANCE: &str = "This conversation listed tool declarations that differ from the Checklist catalog it now uses. A client that ignores notifications/tools/list_changed (Codex lists tools once per session) keeps the older declarations: start a new conversation to load the current ones; new conversations list the refreshed catalog. Calls still reach the service, which checks every argument against the current schema.";

/// What a channel's client knows of its tools.
#[derive(Default)]
pub(super) struct Announced {
    /// The tools that the channel last listed or announced. `None` before either,
    /// because the client may keep a list from an earlier channel of the same shim.
    announced: Option<Listing>,
    /// The tools that the client last listed itself. A client that ignores the
    /// change notice keeps this list.
    declared: Option<Listing>,
    /// A change waits for a reply that the client receives: the shim drops the
    /// reply of a call that the client cancelled.
    pending: bool,
}

impl Announced {
    /// The enrolled conversations' tools, or the host's stored catalog before the
    /// first enrollment. The channel remembers the names that it listed.
    pub(super) fn list<H: Host>(
        &mut self,
        host: &H,
        id: Value,
        enrolled: &Enrollments<H::Session>,
    ) -> Value {
        let stored = stored(host, enrolled);
        let tools = listed(host, enrolled, &stored);
        let listing = listing(&tools);
        self.announced = Some(listing.clone());
        self.declared = Some(listing);
        self.pending = false;
        let mut list = vec![json!({
            "name":"service_info",
            "description":"Read Checklist status for this container conversation.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}
        })];
        list.extend(tools.into_values().cloned());
        json!({"jsonrpc":"2.0","id":id,"result":{"tools":list}})
    }

    /// The shim dropped the last reply, a list or a marked call among them, so the
    /// client may lack the tools that it gave: mark the next reply that it receives.
    pub(super) fn reply_dropped(&mut self) {
        self.announced = None;
        self.pending = true;
    }

    /// Mark the reply of a call that `changed` the enrollments when `tools/list`
    /// would now give other tools than the channel last listed or announced, by
    /// growth, by shrink or by a changed definition, so that the shim sends one notice
    /// for each change. The change of a cancelled call marks the next reply that the
    /// client receives.
    pub(super) fn mark_change<H: Host>(
        &mut self,
        host: &H,
        enrolled: &Enrollments<H::Session>,
        mut reply: Option<BrokerReply>,
        changed: bool,
    ) -> Option<BrokerReply> {
        let changed = changed || self.pending;
        let Some((Value::Object(fields), _)) = reply.as_mut().filter(|_| changed) else {
            return reply;
        };
        self.pending = fields
            .get("error")
            .is_some_and(|error| error["code"] == REQUEST_CANCELLED);
        if self.pending {
            return reply;
        }
        let stored = stored(host, enrolled);
        let current = listing(&listed(host, enrolled, &stored));
        if self.announced.as_ref() != Some(&current) {
            fields.insert(CATALOG_CHANGED.to_owned(), Value::Bool(true));
            self.announced = Some(current);
        }
        reply
    }

    /// Add `tool_catalog` guidance to a `service_info` result when the tools that the
    /// client listed itself differ from the tools that the channel offers now. It names
    /// each changed tool, so an agent whose client lists only once knows which
    /// declarations are older and how to load the current ones.
    pub(super) fn guide<H: Host>(
        &self,
        host: &H,
        enrolled: &Enrollments<H::Session>,
        reply: Option<&mut BrokerReply>,
        service_info: bool,
    ) {
        let (Some((reply, _)), Some(declared), true) = (reply, &self.declared, service_info) else {
            return;
        };
        let stored = stored(host, enrolled);
        let current = listing(&listed(host, enrolled, &stored));
        let changed = changed_tools(declared, &current);
        if changed.is_empty() {
            return;
        }
        let guidance = json!({"current":false,"changed_tools":changed,"next_step":STALE_GUIDANCE});
        attach_to_result(reply, "tool_catalog", guidance);
    }
}

/// The names whose definitions differ between two listings, including added and
/// removed tools.
fn changed_tools<'a>(declared: &'a Listing, current: &'a Listing) -> Vec<&'a str> {
    let mut names: Vec<&str> = declared
        .iter()
        .filter(|(name, print)| current.get(*name) != Some(print))
        .chain(
            current
                .iter()
                .filter(|(name, _)| !declared.contains_key(*name)),
        )
        .map(|(name, _)| name.as_str())
        .collect();
    names.sort_unstable();
    names
}

/// Insert `key` into a successful result's `structuredContent` and keep the JSON text
/// of its first content block equal to it.
fn attach_to_result(reply: &mut Value, key: &str, value: Value) {
    if reply["result"]["isError"] == true {
        return;
    }
    let Some(structured) = reply["result"]["structuredContent"].as_object_mut() else {
        return;
    };
    structured.insert(key.to_owned(), value);
    let text = Value::Object(structured.clone()).to_string();
    if let Some(first) = reply["result"]["content"].get_mut(0)
        && first["type"] == "text"
    {
        first["text"] = Value::String(text);
    }
}

/// The host's stored catalog before the first enrollment, and nothing after it or
/// while discovery is not current.
fn stored<H: Host>(host: &H, enrolled: &Enrollments<H::Session>) -> Tools {
    if enrolled.is_empty() && host.discovery_current() {
        host.stored_catalog()
    } else {
        Tools::default()
    }
}

/// The tools that `tools/list` gives after `service_info`, by name.
fn listed<'a, H: Host>(
    host: &H,
    enrolled: &'a Enrollments<H::Session>,
    stored: &'a Tools,
) -> BTreeMap<&'a str, &'a Value> {
    if !host.discovery_current() {
        return BTreeMap::new();
    }
    let unique = unique_schema_slices(enrolled);
    selected(
        unique
            .into_iter()
            .chain([stored.shared.as_ref(), stored.host.as_slice()]),
        host.git_capture_available(),
        host.read_only(),
    )
}

/// The listed tools by name, each with the fingerprint of its definition.
fn listing(tools: &BTreeMap<&str, &Value>) -> Listing {
    tools
        .iter()
        .map(|(name, tool)| ((*name).to_owned(), fingerprint(tool)))
        .collect()
}

fn fingerprint(tool: &Value) -> u64 {
    let mut hasher = DefaultHasher::new();
    tool.to_string().hash(&mut hasher);
    hasher.finish()
}

/// Each shared catalog once, however many enrolled conversations hold it, and the
/// tools that the host added for each conversation.
fn unique_schema_slices<S>(enrolled: &Enrollments<S>) -> Vec<&[Value]> {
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

/// Each tool of `schemas` that the channel lists, each name once, other than
/// `service_info`, which the list always gives first.
fn selected<'a>(
    schemas: impl Iterator<Item = &'a [Value]>,
    git: bool,
    read_only: bool,
) -> BTreeMap<&'a str, &'a Value> {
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
    tools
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
