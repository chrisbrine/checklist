//! The shared Codex desktop channel lists the newest discovery's definitions (CL-568) and
//! guides each thread against the tools that it can call (CL-700).
use super::{Discovery, Enrolled, admit, guide, list, view};
use checklist_client::commands::mcp::{
    CATALOG_CHANGED, channel::CONVERSATION_PROOF_TOOL, listing::Announced,
};
use serde_json::{Value, json};
use uuid::Uuid;

/// `work_submit` before the capture digest and since it.
fn work_submit(sha256: bool) -> Value {
    let mut capture = json!({"capture_id":{"type":"string"}});
    if sha256 {
        capture["sha256"] = json!({"pattern":"^[a-f0-9]{64}$","type":"string"});
    }
    json!({"name":"work_submit","inputSchema":{"type":"object","properties":{
        "evidence_manifest":{"properties":{"source_capture":{"properties":capture}}}}}})
}

/// A thread's schemas from before a deploy, with a tool that the deploy disables and the
/// conversation-proof tool and `service_info` that the channel lists itself, and after it.
fn before_and_after() -> (Vec<Value>, Vec<Value>) {
    let before = vec![
        json!({"name":"agent_message_send"}),
        json!({"name":CONVERSATION_PROOF_TOOL}),
        json!({"name":"service_info"}),
        work_submit(false),
    ];
    (
        before,
        vec![json!({"name":"service_info"}), work_submit(true)],
    )
}

#[test]
fn the_channel_lists_the_newest_discovery_whatever_the_thread_order() {
    let (before, after) = before_and_after();
    let older_first = vec![(0, before.as_slice()), (1, after.as_slice())];
    let newer_first = vec![(1, after.as_slice()), (0, before.as_slice())];
    for entries in [older_first, newer_first] {
        let tools = view(entries, None);
        assert_eq!(tools.keys().copied().collect::<Vec<_>>(), ["work_submit"]);
        assert_eq!(tools["work_submit"], &after[1]);
    }
    // Before any newer discovery, the older schemas are the current ones.
    let alone = view(vec![(0, before.as_slice())], None);
    assert_eq!(
        alone.keys().copied().collect::<Vec<_>>(),
        ["agent_message_send", "work_submit"]
    );
}

#[test]
fn a_thread_lists_its_own_tools_with_the_current_definitions() {
    let (before, after) = before_and_after();
    let entries = vec![(0, before.as_slice()), (1, after.as_slice())];
    let own = view(entries.clone(), Some(vec![before.as_slice()]));
    assert_eq!(own["work_submit"], &after[1]);
    assert!(own.contains_key("agent_message_send"), "its own grant");
    assert!(!own.contains_key("service_info") && !own.contains_key(CONVERSATION_PROOF_TOOL));
    assert!(view(entries, Some(vec![])).is_empty(), "no live admission");
}

/// A live admission as the catalog reads it.
struct Entry {
    schemas: Vec<Value>,
    discovered: u64,
}

impl Discovery for Entry {
    fn live(&self) -> bool {
        true
    }

    fn schemas(&self) -> &[Value] {
        &self.schemas
    }

    fn discovered(&self) -> u64 {
        self.discovered
    }
}

/// A shared channel driven through the catalog functions that `Threads` uses.
#[derive(Default)]
struct Channel {
    enrolled: Enrolled<Entry>,
    announced: Announced,
    requests: i64,
}

impl Channel {
    /// A `tools/list` with `thread`'s metadata, or none; returns its request ID.
    fn list(&mut self, thread: Option<Uuid>) -> Value {
        self.requests += 1;
        let id = json!(self.requests);
        list(&self.enrolled, &mut self.announced, &id, thread);
        id
    }

    /// Admit `thread` with `schemas`; whether the admitting reply was marked.
    fn admit(&mut self, thread: Uuid, schemas: Vec<Value>) -> bool {
        let mut reply = result();
        let entry = |discovered| Entry {
            schemas,
            discovered,
        };
        admit(
            (&mut self.enrolled, &mut self.announced),
            thread,
            entry,
            &mut reply,
        );
        reply.get(CATALOG_CHANGED) == Some(&Value::Bool(true))
    }

    /// The tools that `thread`'s `service_info` names as changed, or null.
    fn guidance(&self, thread: Uuid) -> Value {
        let mut reply = result();
        guide((&self.enrolled, &self.announced), &mut reply, thread);
        reply["result"]["structuredContent"]["tool_catalog"]["changed_tools"].clone()
    }

    /// A new conversation on the shared connection: it lists without metadata, as Codex
    /// does once when its session starts, and proves.
    fn join(&mut self, thread: Uuid, schemas: Vec<Value>) -> bool {
        self.list(None);
        self.admit(thread, schemas)
    }
}

/// A successful tool result, which a mark or guidance extends.
fn result() -> Value {
    json!({"result":{"structuredContent":{}}})
}

/// A tool whose input schema has `fields`.
fn tool(name: &str, fields: &[&str]) -> Value {
    let fields: serde_json::Map<String, Value> = fields
        .iter()
        .map(|field| ((*field).to_owned(), json!({})))
        .collect();
    json!({"name":name,"inputSchema":{"properties":fields}})
}

/// The tools of a project grant before (`old`) or after the `work_submit` change, with
/// the review grant of another project when `wider`.
fn grant(old: bool, wider: bool) -> Vec<Value> {
    let fields: &[&str] = if old {
        &["capture_id"]
    } else {
        &["capture_id", "sha256"]
    };
    let mut tools = vec![tool("task_get", &["task_id"]), tool("work_submit", fields)];
    if wider {
        tools.push(tool("review_record", &["verdict"]));
    }
    tools
}

fn thread(n: u128) -> Uuid {
    Uuid::from_u128(n)
}

/// A fresh channel whose first thread lists before its proof (only the bootstrap tools),
/// is admitted and lists again after the change notice.
fn first(schemas: Vec<Value>) -> Channel {
    let mut channel = Channel::default();
    assert!(channel.join(thread(1), schemas), "the first admission");
    channel.list(None);
    channel
}

#[test]
fn threads_with_different_grants_are_guided_only_after_a_schema_change() {
    // A wider thread, then a narrower one that joins and lists the wider channel list.
    let mut channel = first(grant(true, true));
    assert!(!channel.join(thread(2), grant(true, false)), "the list kept");
    for joined in [1, 2] {
        assert_eq!(channel.guidance(thread(joined)), Value::Null, "{joined}");
    }
    // A new conversation with the narrower grants is not guided either.
    channel.join(thread(3), grant(true, false));
    assert_eq!(channel.guidance(thread(3)), Value::Null);

    // A thread that discovers the changed `work_submit` marks its admission once, and
    // every thread that listed the earlier definition is guided to that tool alone.
    assert!(channel.join(thread(4), grant(false, false)), "the change");
    for listed_before in [1, 2, 3, 4] {
        let guidance = channel.guidance(thread(listed_before));
        assert_eq!(guidance, json!(["work_submit"]), "{listed_before}");
    }
    // A conversation that lists after the change gets no notice and no guidance, and a
    // thread that lists in its own scope clears its guidance.
    assert!(!channel.join(thread(5), grant(false, false)), "no new change");
    assert_eq!(channel.guidance(thread(5)), Value::Null);
    channel.list(Some(thread(1)));
    assert_eq!(channel.guidance(thread(1)), Value::Null);
    assert_eq!(channel.guidance(thread(2)), json!(["work_submit"]));
}

#[test]
fn a_narrower_thread_is_not_guided_by_a_wider_thread_that_joins_after_it() {
    let mut channel = first(grant(true, false));
    assert!(channel.join(thread(2), grant(true, true)), "the list grew");
    assert_eq!(channel.guidance(thread(1)), Value::Null);
    // The joining thread listed before its review grant reached the channel, so its own
    // declarations lack that tool; a new conversation with that grant lists it.
    assert_eq!(channel.guidance(thread(2)), json!(["review_record"]));
    channel.join(thread(3), grant(true, true));
    assert_eq!(channel.guidance(thread(3)), Value::Null);
}

#[test]
fn an_unscoped_list_on_a_channel_with_one_admission_is_that_threads_list() {
    let mut channel = Channel::default();
    channel.join(thread(1), grant(true, true));
    let every = json!(["review_record", "task_get", "work_submit"]);
    assert_eq!(channel.guidance(thread(1)), every, "only the bootstrap tools");
    let dropped = channel.list(None);
    assert_eq!(channel.guidance(thread(1)), Value::Null);
    // The shim dropped that list's reply, so the thread keeps its earlier list.
    channel.announced.reply_dropped(&dropped);
    assert_eq!(channel.guidance(thread(1)), every);
    channel.list(None);
    assert_eq!(channel.guidance(thread(1)), Value::Null);
    // With a second admission an unscoped list is a joining thread's, so the first keeps
    // the earlier definition that it declared.
    channel.join(thread(2), grant(false, true));
    assert_eq!(channel.guidance(thread(1)), json!(["work_submit"]));
    channel.list(None);
    assert_eq!(channel.guidance(thread(1)), json!(["work_submit"]));
}
