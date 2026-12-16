//! The tools that a shared channel lists, its list change marks and its catalog guidance
//! (CL-568). Each thread keeps the schemas that it discovered at proof; the channel lists
//! the current definitions of the newest discovery, as the container relay does, so a
//! thread admitted before a schema change no longer gives its definitions to the others.

use super::{Admitted, Threads};
use checklist_client::commands::mcp::{
    channel::{CONVERSATION_PROOF_TOOL, SharedEnrollment, proof_acceptance, proof_catalog},
    listing,
};
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::BTreeMap};
use uuid::Uuid;

impl Threads {
    /// `tools/list` for `thread`, or for the channel when the request names none.
    /// Unscoped discovery uses only cached tool definitions and no credentials.
    pub(super) fn catalog(&mut self, id: Value, thread: Option<Uuid>) -> Value {
        let tools = listed(&self.enrolled, thread);
        self.announced
            .listed(&id, &[thread], &listing::listing(&tools));
        let mut reply = proof_catalog(id);
        let catalog = reply["result"]["tools"]
            .as_array_mut()
            .expect("proof catalog");
        catalog.push(json!({
            "name":"service_info",
            "description":"Read Checklist status or start proof for the current Codex app thread.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}
        }));
        catalog.extend(tools.into_values().cloned());
        reply
    }

    /// Admit `thread` with the schemas that it discovered, as the channel's newest
    /// discovery, and accept its proof with a mark when its list changed.
    pub(super) fn admit(
        &mut self,
        thread: Uuid,
        (session, attempt, schemas): (SharedEnrollment, Uuid, Vec<Value>),
        reply: Value,
    ) -> Value {
        let discovered = next_discovery(&self.enrolled);
        let entry = Admitted {
            session,
            attempt,
            schemas,
            discovered,
        };
        self.enrolled.insert(thread, entry);
        let mut accepted = proof_acceptance(reply);
        self.mark(&mut accepted, thread);
        accepted
    }

    /// `thread` was admitted or lost its admission: mark its reply when the tools that it
    /// would list now differ from what the channel last listed or announced to it.
    pub(super) fn mark(&mut self, reply: &mut Value, thread: Uuid) {
        if self.enrolled.contains_key(&thread) {
            self.announced.enrolled(thread);
        }
        self.forget_released();
        let enrolled = &self.enrolled;
        self.announced.mark(reply, (Some(thread), true), |scope| {
            listing::listing(&listed(enrolled, scope))
        });
    }

    /// Add `tool_catalog` guidance to `thread`'s `service_info` result when the tools
    /// that it listed differ from the tools that it would list now.
    pub(super) fn guide(&self, reply: &mut Value, thread: Uuid) {
        self.announced.guide(reply, thread, |scope| {
            listing::listing(&listed(&self.enrolled, scope))
        });
    }

    /// Forget the lists of threads that the channel no longer admits.
    pub(super) fn forget_released(&mut self) {
        let enrolled = &self.enrolled;
        self.announced
            .retain(|thread| enrolled.contains_key(thread));
    }
}

/// The number of the next discovery on the channel: a later one read a newer catalog.
fn next_discovery(enrolled: &BTreeMap<Uuid, Admitted>) -> u64 {
    enrolled
        .values()
        .map(|entry| entry.discovered + 1)
        .max()
        .unwrap_or_default()
}

fn listed(enrolled: &BTreeMap<Uuid, Admitted>, thread: Option<Uuid>) -> BTreeMap<&str, &Value> {
    let live = |entry: &&Admitted| !entry.session.expired();
    let entries = enrolled
        .values()
        .filter(live)
        .map(|entry| (entry.discovered, entry.schemas.as_slice()));
    let own = thread.map(|thread| {
        let entry = enrolled.get(&thread).filter(live);
        entry.map(|entry| entry.schemas.as_slice())
    });
    view(entries.collect(), own)
}

/// The tools of the live discoveries `(number, schemas)`: the channel's list for `own`
/// `None`, or a thread's own list for `Some`, its own tools with the current definitions
/// (empty when it holds no live admission).
fn view<'a>(
    mut entries: Vec<(u64, &'a [Value])>,
    own: Option<Option<&'a [Value]>>,
) -> BTreeMap<&'a str, &'a Value> {
    entries.sort_by_key(|(discovered, _)| Reverse(*discovered));
    let current = listing::current(entries.into_iter().map(|(_, schemas)| schemas));
    let tools = match own {
        None => current,
        Some(own) => own.map_or_else(BTreeMap::new, |own| listing::refreshed(own, &current)),
    };
    tools
        .into_iter()
        .filter(|(name, _)| !matches!(*name, "service_info" | CONVERSATION_PROOF_TOOL))
        .collect()
}

#[cfg(test)]
mod tests;
