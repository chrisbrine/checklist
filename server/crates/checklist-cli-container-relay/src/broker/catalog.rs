//! Tool discovery, list change marks and read-only filtering for a broker channel.

use super::{ConversationTarget, Enrolled, Host, Tools};
use checklist_client::commands::mcp::channel::{BrokerReply, CONVERSATION_PROOF_TOOL};
use checklist_client::commands::mcp::listing::{self, Listing};
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::Arc};
use uuid::Uuid;

type Enrollments<S> = BTreeMap<ConversationTarget, Enrolled<S>>;

/// What a channel's client knows of its tools. The channel lists the same tools to
/// every conversation, so it lists and marks in the channel's scope. A `tools/list`
/// names no conversation: on a channel that carries one conversation it is also that
/// conversation's list, and on a pooled channel it is a joining conversation's (Codex
/// lists once per conversation), so each enrolled conversation keeps the channel's list
/// of its enrollment (CL-568).
pub(super) struct Announced(listing::Announced);

impl Announced {
    /// Restore any declared listings recorded before a container host restart (CL-701).
    pub(super) fn restored<H: Host>(host: &H) -> Self {
        let (snapshot, reconnected) = host.declared_catalog();
        Self(listing::Announced::from_declared(snapshot, reconnected))
    }

    /// The enrolled conversations' tools, or the host's stored catalog before the
    /// first enrollment. The channel remembers what it listed.
    pub(super) fn list<H: Host>(
        &mut self,
        host: &H,
        id: Value,
        enrolled: &Enrollments<H::Session>,
    ) -> Value {
        let stored = stored(host, enrolled);
        let tools = listed(host, enrolled, &stored);
        let mut conversations = enrolled.keys().map(|target| target.conversation);
        let only = conversations
            .next()
            .filter(|only| conversations.all(|other| other == *only));
        self.0.listed(&id, &[None, only], &listing::listing(&tools));
        host.remember_declared(self.0.declared_snapshot());
        let mut list = vec![json!({
            "name":"service_info",
            "description":"Read Checklist status for this container conversation.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}
        })];
        list.extend(tools.into_values().cloned());
        json!({"jsonrpc":"2.0","id":id,"result":{"tools":list}})
    }

    /// The shim dropped the reply to `id`, a list or a marked call among them, so the
    /// client may lack the tools that it gave: mark the next reply that it receives.
    pub(super) fn reply_dropped<H: Host>(&mut self, host: &H, id: &Value) {
        self.0.reply_dropped(id);
        host.remember_declared(self.0.declared_snapshot());
    }

    /// `conversation` enrolled: keep the channel's last list unless it already has its own.
    pub(super) fn enrolled<H: Host>(&mut self, host: &H, conversation: Uuid) {
        self.0.enrolled(conversation);
        host.remember_declared(self.0.declared_snapshot());
    }

    /// Forget `conversation` once it is no longer enrolled (eviction or revocation).
    pub(super) fn forget_if_absent<H: Host>(
        &mut self,
        host: &H,
        conversation: Uuid,
        enrolled: &Enrollments<H::Session>,
    ) {
        if !enrolled
            .keys()
            .any(|target| target.conversation == conversation)
        {
            self.0.forget(conversation);
            host.remember_declared(self.0.declared_snapshot());
        }
    }

    /// Whether a catalog change notice is pending delivery on the next reply.
    pub(super) fn has_pending(&self) -> bool {
        self.0.has_pending()
    }

    /// Mark the reply of a call that `changed` the enrollments when `tools/list` would
    /// now give other tools than the channel last listed or announced, by growth, by
    /// shrink or by a changed definition.
    pub(super) fn mark_change<H: Host>(
        &mut self,
        host: &H,
        enrolled: &Enrollments<H::Session>,
        mut reply: Option<BrokerReply>,
        changed: bool,
    ) -> Option<BrokerReply> {
        if let Some((reply, _)) = reply.as_mut() {
            self.0
                .mark(reply, (None, changed), |_| current(host, enrolled));
        }
        reply
    }

    /// Add `tool_catalog` guidance to a `service_info` result of `conversation` when the
    /// tools that it listed differ from the tools that the channel offers now.
    pub(super) fn guide<H: Host>(
        &self,
        host: &H,
        enrolled: &Enrollments<H::Session>,
        reply: Option<&mut BrokerReply>,
        conversation: Option<Uuid>,
    ) {
        if let (Some((reply, _)), Some(conversation)) = (reply, conversation) {
            self.0
                .guide(reply, conversation, |_| current(host, enrolled));
        }
    }
}

fn current<H: Host>(host: &H, enrolled: &Enrollments<H::Session>) -> Listing {
    let stored = stored(host, enrolled);
    listing::listing(&listed(host, enrolled, &stored))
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

/// The tools that `tools/list` gives after `service_info`, by name: the current
/// definitions of the newest discoveries (`listing::current`).
fn listed<'a, H: Host>(
    host: &H,
    enrolled: &'a Enrollments<H::Session>,
    stored: &'a Tools,
) -> BTreeMap<&'a str, &'a Value> {
    if !host.discovery_current() {
        return BTreeMap::new();
    }
    let catalogs = newest_first(enrolled)
        .into_iter()
        .chain([stored.shared.as_ref(), stored.host.as_slice()]);
    let (git, read_only) = (host.git_capture_available(), host.read_only());
    listing::current(catalogs)
        .into_iter()
        .filter(|(name, tool)| {
            !matches!(*name, "service_info" | CONVERSATION_PROOF_TOOL)
                && (git || *name != "work_source_capture")
                && (!read_only || is_read_only_tool(tool))
        })
        .collect()
}

/// Each shared catalog once, however many enrolled conversations hold it, and the
/// tools that the host added for each conversation, the newest discovery first.
fn newest_first<S>(enrolled: &Enrollments<S>) -> Vec<&[Value]> {
    let mut entries: Vec<&Enrolled<S>> = enrolled.values().collect();
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.discovered));
    let mut seen = Vec::new();
    let mut catalogs = Vec::new();
    for Enrolled { tools, .. } in entries {
        let address = Arc::as_ptr(&tools.shared);
        if !seen.contains(&address) {
            seen.push(address);
            catalogs.push(tools.shared.as_ref());
        }
        catalogs.push(tools.host.as_slice());
    }
    catalogs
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
