//! The tools that a broker channel lists for the conversations that it carries, and what
//! its client was told of them (CL-568). The container relay and the Mac Codex desktop
//! channel share this, so both list the current definitions after a schema change.

use super::asset::WORKSPACE_ADAPTED;
use crate::frames::CATALOG_CHANGED;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use uuid::Uuid;

/// The JSON-RPC code of the reply to a call that the shim cancelled. The shim drops
/// that reply.
pub const REQUEST_CANCELLED: i64 = -32800;

/// The `service_info` guidance when a conversation's own tool list is older than the
/// tools that its channel offers now.
pub const STALE_GUIDANCE: &str = "This conversation listed tool declarations that differ from the Checklist catalog it now uses. A client that ignores notifications/tools/list_changed (Codex lists tools once per session) keeps the older declarations: start a new conversation to load the current ones. Calls still reach the service, which checks every argument against the current schema.";

/// The `service_info` guidance when a container channel reconnected after a host
/// restart without a recorded tool list, so Checklist cannot confirm that its
/// declarations match the current catalog (CL-701).
pub const RECONNECT_GUIDANCE: &str = "This channel reconnected after a container host restart without a recorded tool list, so Checklist cannot confirm that this conversation's declared tool schemas match the current catalog. A client that ignores notifications/tools/list_changed (Codex lists tools once per session) keeps its earlier declarations: start a new conversation to load the current ones. Calls still reach the service, which checks every argument against the current schema.";

/// A fingerprint of each listed tool's definition by name: a schema-only change keeps
/// the names but changes a fingerprint.
pub type Listing = BTreeMap<String, u64>;

/// The tool listings declared on a channel and its enrolled conversations, retained
/// across a container host restart so reconnect guidance stays accurate (CL-701).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeclaredSnapshot {
    pub channel: Option<Listing>,
    pub conversations: BTreeMap<Uuid, Listing>,
}

/// The tools of the catalogs that conversations discovered, given newest first: each
/// name once, from the newest catalog that lists it. A catalog that defines a tool
/// differently from a newer catalog came from an earlier service catalog, so none of
/// its tools are listed, and a schema change or a removed tool reaches the list once
/// one conversation discovers the new catalog. Tools that a broker adapts to its own
/// workspace access may differ between current catalogs, so they do not count.
pub fn current<'a>(
    catalogs: impl IntoIterator<Item = &'a [Value]>,
) -> BTreeMap<&'a str, &'a Value> {
    let mut tools = BTreeMap::new();
    for catalog in catalogs {
        if superseded(&tools, catalog) {
            continue;
        }
        for (name, tool) in catalog.iter().filter_map(named) {
            tools.entry(name).or_insert(tool);
        }
    }
    tools
}

/// `own` with each definition replaced by the current one, other than the tools that
/// its broker adapted to its workspace: what a refreshed list of one conversation gives.
pub fn refreshed<'a>(
    own: &'a [Value],
    current: &BTreeMap<&'a str, &'a Value>,
) -> BTreeMap<&'a str, &'a Value> {
    own.iter()
        .filter_map(named)
        .map(|(name, tool)| match current.get(name) {
            Some(newer) if !WORKSPACE_ADAPTED.contains(&name) => (name, *newer),
            _ => (name, tool),
        })
        .collect()
}

fn superseded(newer: &BTreeMap<&str, &Value>, catalog: &[Value]) -> bool {
    catalog.iter().filter_map(named).any(|(name, tool)| {
        !WORKSPACE_ADAPTED.contains(&name) && newer.get(name).is_some_and(|known| *known != tool)
    })
}

fn named(tool: &Value) -> Option<(&str, &Value)> {
    Some((tool["name"].as_str()?, tool))
}

/// The listed tools by name, each with the fingerprint of its definition.
pub fn listing(tools: &BTreeMap<&str, &Value>) -> Listing {
    tools
        .iter()
        .map(|(name, tool)| ((*name).to_owned(), fingerprint(tool)))
        .collect()
}

fn fingerprint(tool: &Value) -> u64 {
    let digest = Digest::hash(tool.to_string().as_bytes());
    let bytes: [u8; 8] = digest.as_bytes()[..8]
        .try_into()
        .expect("SHA-256 digest has at least 8 bytes");
    u64::from_be_bytes(bytes)
}

/// The list of a conversation, or the channel's list for a request that names none.
type Scope = Option<Uuid>;

/// The request ID of a list, with each scope's list before it.
type Undo = (Value, Vec<(Scope, Option<Listing>)>);

/// What a channel's client knows of its tools.
#[derive(Default)]
pub struct Announced {
    /// The tools that the channel last listed or announced in each scope. Empty before
    /// either, because the client may keep a list from an earlier channel of the shim.
    announced: BTreeMap<Scope, Listing>,
    /// The tools that each conversation listed itself, or that the channel listed for a
    /// request that named none. A client that ignores the change notice keeps them.
    declared: BTreeMap<Scope, Listing>,
    /// The undo of the last list, for a reply that the shim drops.
    last_list: Option<Undo>,
    /// A change waits for a reply that the client receives: the shim drops the reply
    /// of a call that the client cancelled.
    pending: bool,
    /// True when this channel reconnected after a container host restart (CL-701).
    reconnected: bool,
}

impl Announced {
    /// Restore a channel's previously declared tool listings after a host restart.
    pub fn from_declared(snapshot: DeclaredSnapshot, reconnected: bool) -> Self {
        let mut declared = BTreeMap::new();
        if let Some(channel) = snapshot.channel {
            declared.insert(None, channel);
        }
        for (conversation, listing) in snapshot.conversations {
            declared.insert(Some(conversation), listing);
        }
        Self {
            declared,
            reconnected,
            ..Self::default()
        }
    }

    /// Whether a previously detected catalog change is still waiting for a delivered reply.
    pub fn has_pending(&self) -> bool {
        self.pending
    }

    /// Snapshot the channel's and conversations' declared tool listings for persistence.
    pub fn declared_snapshot(&self) -> DeclaredSnapshot {
        let channel = self.declared.get(&None).cloned();
        let conversations = self
            .declared
            .iter()
            .filter_map(|(scope, listing)| Some(((*scope)?, listing.clone())))
            .collect();
        DeclaredSnapshot {
            channel,
            conversations,
        }
    }

    /// Forget one conversation's listings after an explicit eviction or revocation.
    pub fn forget(&mut self, conversation: Uuid) {
        let scope = Some(conversation);
        self.declared.remove(&scope);
        self.announced.remove(&scope);
    }

    /// The channel answered `tools/list` request `id` with `listing`, the list of each
    /// of `scopes`.
    pub fn listed(&mut self, id: &Value, scopes: &[Scope], listing: &Listing) {
        let mut earlier = Vec::new();
        for scope in scopes {
            self.announced.insert(*scope, listing.clone());
            earlier.push((*scope, self.declared.insert(*scope, listing.clone())));
        }
        self.last_list = Some((id.clone(), earlier));
        self.pending = false;
    }

    /// A conversation enrolled: it keeps the channel's last list until it lists itself.
    pub fn enrolled(&mut self, conversation: Uuid) {
        if let Some(channel) = self.declared.get(&None).cloned() {
            self.declared.entry(Some(conversation)).or_insert(channel);
        }
    }

    /// Forget the lists of conversations that the channel no longer carries.
    pub fn retain(&mut self, carried: impl Fn(&Uuid) -> bool) {
        let keep = |scope: &Scope, _: &mut Listing| scope.as_ref().is_none_or(&carried);
        self.declared.retain(keep);
        self.announced.retain(keep);
    }

    /// The shim dropped the reply to `id`, so the client may lack the tools that it
    /// gave: mark the next reply that it receives, and when it was a list, each scope
    /// keeps its earlier list.
    pub fn reply_dropped(&mut self, id: &Value) {
        self.announced.clear();
        self.pending = true;
        let Some((_, earlier)) = self.last_list.take_if(|(listed, _)| listed == id) else {
            return;
        };
        // In reverse, so that a scope listed twice keeps its list from before both.
        for (scope, earlier) in earlier.into_iter().rev() {
            match earlier {
                Some(earlier) => self.declared.insert(scope, earlier),
                None => self.declared.remove(&scope),
            };
        }
    }

    /// Mark `reply` to `conversation`'s call that `changed` the enrollments when its list
    /// now gives other tools than the channel last listed or announced to it, by growth,
    /// by shrink or by a changed definition, so that the shim sends one notice for each
    /// change. The change of a cancelled call marks the next reply that the client
    /// receives. `current` gives the list of a scope, as for `guide`.
    pub fn mark(
        &mut self,
        reply: &mut Value,
        (conversation, changed): (Scope, bool),
        current: impl FnOnce(Scope) -> Listing,
    ) {
        let Value::Object(fields) = reply else {
            return;
        };
        if !(changed || self.pending) {
            return;
        }
        self.pending = fields
            .get("error")
            .is_some_and(|error| error["code"] == REQUEST_CANCELLED);
        if self.pending {
            return;
        }
        let scope = scope_of(&self.announced, conversation);
        let current = current(scope);
        if self.announced.get(&scope) != Some(&current) {
            fields.insert(CATALOG_CHANGED.to_owned(), Value::Bool(true));
            self.announced.insert(scope, current);
        }
    }

    /// Add `tool_catalog` guidance to a `service_info` result when the tools that the
    /// conversation listed differ from the tools that `current` gives it now, naming each
    /// changed tool. `current` gives the list of a scope: the conversation's own, or the
    /// channel's when the conversation never listed in its own scope.
    pub fn guide(
        &self,
        reply: &mut Value,
        conversation: Uuid,
        current: impl FnOnce(Scope) -> Listing,
    ) {
        let scope = scope_of(&self.declared, Some(conversation));
        let Some(declared) = self.declared.get(&scope) else {
            self.attach_reconnect_guidance(reply);
            return;
        };
        let current = current(scope);
        let changed = changed_tools(declared, &current);
        if !changed.is_empty() {
            let guidance =
                json!({"current":false,"changed_tools":changed,"next_step":STALE_GUIDANCE});
            attach_to_result(reply, "tool_catalog", guidance);
        }
    }

    fn attach_reconnect_guidance(&self, reply: &mut Value) {
        if !self.reconnected {
            return;
        }
        let guidance = json!({
            "current": false,
            "changed_tools": [],
            "next_step": RECONNECT_GUIDANCE,
        });
        attach_to_result(reply, "tool_catalog", guidance);
    }
}

/// The conversation's own scope when it has a list there, or else the channel's.
fn scope_of(lists: &BTreeMap<Scope, Listing>, conversation: Scope) -> Scope {
    conversation.filter(|_| lists.contains_key(&conversation))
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

/// Insert `key` into a successful tool result's `structuredContent` and keep the JSON
/// text of its first content block equal to it when that text is a JSON object.
pub fn attach_to_result(reply: &mut Value, key: &str, value: Value) {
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
        && first["text"]
            .as_str()
            .is_some_and(|text| serde_json::from_str::<Value>(text).is_ok_and(|v| v.is_object()))
    {
        first["text"] = Value::String(text);
    }
}

#[cfg(test)]
mod tests;
