//! Tool discovery, list change marks and read-only filtering for a broker channel.

use super::{ConversationTarget, Enrolled, Host, REQUEST_CANCELLED, Tools};
use checklist_client::commands::mcp::CATALOG_CHANGED;
use checklist_client::commands::mcp::channel::{BrokerReply, CONVERSATION_PROOF_TOOL};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};

type Enrollments<S> = BTreeMap<ConversationTarget, Enrolled<S>>;

/// What a channel's client knows of its tools.
#[derive(Default)]
pub(super) struct Announced {
    /// The tool names that the channel last listed or announced. `None` before
    /// either, because the client may keep a list from an earlier channel of the
    /// same shim.
    names: Option<Vec<String>>,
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
        self.names = Some(names(&tools));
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
        self.names = None;
        self.pending = true;
    }

    /// Mark the reply of a call that `changed` the enrollments when `tools/list`
    /// would now give other names than the channel last listed or announced, by
    /// growth or by shrink, so that the shim sends one notice for each change. The
    /// change of a cancelled call marks the next reply that the client receives.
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
        let current = names(&listed(host, enrolled, &stored));
        if self.names.as_ref() != Some(&current) {
            fields.insert(CATALOG_CHANGED.to_owned(), Value::Bool(true));
            self.names = Some(current);
        }
        reply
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

/// The names of `tools`, which `tools/list` gives in this order after `service_info`.
fn names(tools: &BTreeMap<&str, &Value>) -> Vec<String> {
    tools.keys().map(|name| (*name).to_owned()).collect()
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
