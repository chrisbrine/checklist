//! The shared Codex desktop channel lists the newest discovery's definitions (CL-568).
use super::view;
use checklist_client::commands::mcp::channel::CONVERSATION_PROOF_TOOL;
use serde_json::{Value, json};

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
    let own = view(entries.clone(), Some(Some(before.as_slice())));
    assert_eq!(own["work_submit"], &after[1]);
    assert!(own.contains_key("agent_message_send"), "its own grant");
    assert!(!own.contains_key("service_info") && !own.contains_key(CONVERSATION_PROOF_TOOL));
    assert!(view(entries, Some(None)).is_empty(), "no live admission");
}
