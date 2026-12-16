//! The tools that a shared channel lists, its list change marks and its catalog guidance
//! (CL-568, CL-700). Each thread keeps the schemas that it discovered at proof; the
//! channel lists the current definitions of the newest discovery, as the container relay
//! does, so a thread admitted before a schema change no longer gives its definitions to
//! the others. Guidance judges each thread by the tools that it can call, so another
//! thread's grants never make it stale.

use super::{Admitted, Threads};
use checklist_client::commands::mcp::{
    channel::{CONVERSATION_PROOF_TOOL, SharedEnrollment, proof_acceptance, proof_catalog},
    listing::{self, Announced, Offered},
};
use serde_json::{Value, json};
use std::{cmp::Reverse, collections::BTreeMap};
use uuid::Uuid;

impl Threads {
    /// `tools/list` for `thread`, or for the channel when the request names none.
    /// Unscoped discovery uses only cached tool definitions and no credentials.
    pub(super) fn catalog(&mut self, id: Value, thread: Option<Uuid>) -> Value {
        let tools = list(&self.enrolled, &mut self.announced, &id, thread);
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
        let mut accepted = proof_acceptance(reply);
        let admitted = |discovered| Admitted {
            session,
            attempt,
            schemas,
            discovered,
        };
        let channel = (&mut self.enrolled, &mut self.announced);
        admit(channel, thread, admitted, &mut accepted);
        accepted
    }

    /// `thread` lost its admission: mark its reply (`mark`).
    pub(super) fn mark(&mut self, reply: &mut Value, thread: Uuid) {
        mark((&self.enrolled, &mut self.announced), reply, thread);
    }

    /// Add `tool_catalog` guidance to `thread`'s `service_info` result (`guide`).
    pub(super) fn guide(&self, reply: &mut Value, thread: Uuid) {
        guide((&self.enrolled, &self.announced), reply, thread);
    }

    /// Forget the lists of threads that the channel no longer admits.
    pub(super) fn forget_released(&mut self) {
        forget_released(&self.enrolled, &mut self.announced);
    }
}

/// What the catalog reads of an admitted thread.
trait Discovery {
    /// Whether the admission is still live.
    fn live(&self) -> bool;
    /// The tools that the thread discovered at proof.
    fn schemas(&self) -> &[Value];
    /// The number of its discovery on the channel: a later one read a newer catalog.
    fn discovered(&self) -> u64;
}

impl Discovery for Admitted {
    fn live(&self) -> bool {
        !self.session.expired()
    }

    fn schemas(&self) -> &[Value] {
        &self.schemas
    }

    fn discovered(&self) -> u64 {
        self.discovered
    }
}

type Enrolled<E> = BTreeMap<Uuid, E>;
type Tools<'a> = BTreeMap<&'a str, &'a Value>;

/// List the tools of `thread`, or of the channel when the request names none, and
/// remember them. On a channel with exactly one live admission a list that names no
/// thread is that thread's own list too, as on the container relay, so a thread that
/// lists again without metadata keeps the tools that it was given.
fn list<'a, E: Discovery>(
    enrolled: &'a Enrolled<E>,
    announced: &mut Announced,
    id: &Value,
    thread: Option<Uuid>,
) -> Tools<'a> {
    let tools = listed(enrolled, thread);
    let holder = thread.or_else(|| only_live(enrolled));
    announced.listed(id, &[thread, holder], &listing::listing(&tools));
    tools
}

/// Admit `thread` with the entry that `admitted` makes from the number of its discovery,
/// then mark `reply`.
fn admit<E: Discovery>(
    (enrolled, announced): (&mut Enrolled<E>, &mut Announced),
    thread: Uuid,
    admitted: impl FnOnce(u64) -> E,
    reply: &mut Value,
) {
    let discovered = enrolled
        .values()
        .map(|entry| entry.discovered() + 1)
        .max()
        .unwrap_or_default();
    enrolled.insert(thread, admitted(discovered));
    mark((&*enrolled, announced), reply, thread);
}

/// `thread` was admitted or lost its admission: mark its reply when the tools that it
/// would list now differ from what the channel last listed or announced to it.
fn mark<E: Discovery>(
    (enrolled, announced): (&Enrolled<E>, &mut Announced),
    reply: &mut Value,
    thread: Uuid,
) {
    if enrolled.contains_key(&thread) {
        announced.enrolled(thread);
    }
    forget_released(enrolled, announced);
    announced.mark(reply, (Some(thread), true), |scope| {
        listing::listing(&listed(enrolled, scope))
    });
}

/// Add `tool_catalog` guidance to `thread`'s `service_info` result when its declarations
/// are out of date against the tools that it can call now: its own tools with their
/// current definitions. A declared tool that it cannot call is out of date only when no
/// live admission can call it, so a wider grant of another thread never counts.
fn guide<E: Discovery>(
    (enrolled, announced): (&Enrolled<E>, &Announced),
    reply: &mut Value,
    thread: Uuid,
) {
    let offered = || Offered {
        own: listing::listing(&listed(enrolled, Some(thread))),
        channel: listing::listing(&granted(enrolled)),
    };
    announced.guide(reply, thread, offered);
}

fn forget_released<E>(enrolled: &Enrolled<E>, announced: &mut Announced) {
    announced.retain(|thread| enrolled.contains_key(thread));
}

/// The thread of the channel's only live admission.
fn only_live<E: Discovery>(enrolled: &Enrolled<E>) -> Option<Uuid> {
    let mut live = enrolled.iter().filter(|(_, entry)| entry.live());
    let only = live.next().map(|(thread, _)| *thread);
    only.filter(|_| live.next().is_none())
}

/// The tools that `tools/list` gives: the channel's for `None`, or a thread's own.
fn listed<E: Discovery>(enrolled: &Enrolled<E>, thread: Option<Uuid>) -> Tools<'_> {
    let own = thread.map(|thread| {
        let entry = enrolled.get(&thread).filter(|entry| entry.live());
        entry.map(E::schemas).into_iter().collect()
    });
    view(discoveries(enrolled), own)
}

/// Every tool that a live admission can call, with the current definitions.
fn granted<E: Discovery>(enrolled: &Enrolled<E>) -> Tools<'_> {
    let live = enrolled.values().filter(|entry| entry.live());
    view(discoveries(enrolled), Some(live.map(E::schemas).collect()))
}

fn discoveries<E: Discovery>(enrolled: &Enrolled<E>) -> Vec<(u64, &[Value])> {
    let live = enrolled.values().filter(|entry| entry.live());
    live.map(|entry| (entry.discovered(), entry.schemas()))
        .collect()
}

/// The tools of the live discoveries `(number, schemas)`: the channel's list for `own`
/// `None`, or for `Some` the tools of those own catalogs with the current definitions
/// (empty for none).
fn view<'a>(mut entries: Vec<(u64, &'a [Value])>, own: Option<Vec<&'a [Value]>>) -> Tools<'a> {
    entries.sort_by_key(|(discovered, _)| Reverse(*discovered));
    let current = listing::current(entries.into_iter().map(|(_, schemas)| schemas));
    let tools = match own {
        None => current,
        Some(own) => own
            .into_iter()
            .flat_map(|own| listing::refreshed(own, &current))
            .collect(),
    };
    tools
        .into_iter()
        .filter(|(name, _)| !matches!(*name, "service_info" | CONVERSATION_PROOF_TOOL))
        .collect()
}

#[cfg(test)]
mod tests;
