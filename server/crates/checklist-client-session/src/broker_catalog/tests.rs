use super::*;
use crate::shim_protocol::{ShimInitConfig, initialize_reply};
use checklist_client_transport::frames::CATALOG_CHANGED;
use checklist_client_transport::mcp::instructions::session_instructions;

fn def(name: &str, desc: &str, read_only: bool) -> Value {
    json!({"name": name, "description": desc, "annotations": {"readOnlyHint": read_only}})
}

fn empty_service_info() -> Value {
    json!({"jsonrpc": "2.0", "id": 2, "result": {"isError": false, "content": [{"type": "text", "text": "{}"}], "structuredContent": {}}})
}

#[test]
fn initialize_reply_suppresses_proof_when_not_needed() {
    let req = json!({"params": {"protocolVersion": "2025-11-25"}});
    let mut initialized = false;
    let base = ShimInitConfig {
        disconnected_notice: "Disconnected.",
        server_version: "0.1.0",
        connected: true,
        needs_proof: false,
        list_changed: true,
        resources: true,
    };
    let no_proof = initialize_reply(&req, json!(1), &mut initialized, base).unwrap();
    assert!(initialized);
    assert_eq!(
        no_proof["result"]["instructions"],
        session_instructions(false)
    );
    assert_eq!(
        no_proof["result"]["capabilities"]["tools"],
        json!({"listChanged": true})
    );

    let with_proof = initialize_reply(
        &req,
        json!(2),
        &mut initialized,
        ShimInitConfig {
            needs_proof: true,
            ..base
        },
    )
    .unwrap();
    assert_eq!(
        with_proof["result"]["instructions"],
        session_instructions(true)
    );

    let disconnected = initialize_reply(
        &req,
        json!(3),
        &mut initialized,
        ShimInitConfig {
            connected: false,
            resources: false,
            ..base
        },
    )
    .unwrap();
    assert!(
        disconnected["result"]["instructions"]
            .as_str()
            .unwrap()
            .ends_with("Disconnected.")
    );
    assert!(
        disconnected["result"]["capabilities"]
            .get("resources")
            .is_none()
    );
}

#[test]
fn filter_and_encode_list_frame_prefix_service_info_and_strip_proof_tool() {
    let items = [
        def("task_context", "Work: Read ticket context.", true),
        def("work_source_capture", "Work: Capture git source.", true),
        def("policy_apply", "Admin: Apply project policy.", false),
        def(CONVERSATION_PROOF_TOOL, "Work: Proof tool.", false),
    ];
    let merged = listing::current([items.as_slice()]);
    let ro = filter_listed_tools(merged.clone(), false, true);
    assert_eq!(ro.keys().copied().collect::<Vec<_>>(), ["task_context"]);

    let rw = filter_listed_tools(merged, true, false);
    assert_eq!(
        rw.keys().copied().collect::<Vec<_>>(),
        ["policy_apply", "task_context", "work_source_capture"]
    );

    let frame = encode_list_frame(&json!(7), &rw).unwrap();
    let parsed: Value = serde_json::from_slice(&frame).unwrap();
    let listed = parsed["result"]["tools"].as_array().unwrap();
    assert_eq!(listed[0]["name"], "service_info");
    assert!(
        listed[0]["description"]
            .as_str()
            .unwrap()
            .starts_with("Work: ")
    );
    assert_eq!(listed.len(), 4);
}

#[test]
fn tool_index_and_mac_local_lifecycle_track_sets_drift_and_revocation() {
    let mut announced = Announced::default();
    let pre = stored_or_fallback(None);
    assert_eq!(pre.len(), 1);
    assert!(
        pre[0]["description"]
            .as_str()
            .unwrap()
            .starts_with("Work: ")
    );
    let listed = record_listed(&mut announced, &json!(1), None, &pre);
    assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 1);

    let pin = Uuid::new_v4();
    announced.enrolled(pin);
    let post = sanitize_tools(vec![
        def("task_context", "Work: Read ticket.", true),
        def("triage_overview", "Coordination: Overview.", true),
        def("review_record", "Review: Record verdict.", false),
        def("policy_get", "Admin: Read policy.", true),
        def(CONVERSATION_PROOF_TOOL, "Work: Proof.", false),
    ]);
    assert_eq!(post.len(), 5);
    assert!(!post.iter().any(|t| t["name"] == CONVERSATION_PROOF_TOOL));

    let mut reply = empty_service_info();
    decorate_local_reply(&mut announced, &mut reply, pin, (true, true), &post);
    assert_eq!(reply[CATALOG_CHANGED], json!(true));
    let sc = &reply["result"]["structuredContent"];
    assert_eq!(sc["tool_catalog"]["current"], false);
    assert_eq!(sc["tool_index"]["authoritative"], "tools/list");
    assert_eq!(sc["tool_index"]["total"], 5);
    assert_eq!(sc["tool_index"]["read_only_count"], 4);
    assert_eq!(
        sc["tool_index"]["counts"],
        json!({"Work": 2, "Coordination": 1, "Review": 1, "Admin": 1})
    );
    assert!(sc["tool_index"]["sets_guide"]["Admin"].is_string());

    let mut revoked = empty_service_info();
    mark_revoked_reply(&mut announced, &mut revoked, pin, std::iter::empty());
    assert_eq!(revoked[CATALOG_CHANGED], json!(true));
}

#[test]
fn tool_index_counts_unlabelled_other_tools_in_counts_and_total() {
    let items = [
        def("task_context", "Work: Read ticket.", true),
        def("custom_probe", "Unlabelled probe.", true),
    ];
    let listed = listing::current([items.as_slice()]);
    let mut reply = empty_service_info();
    attach_tool_index_map(&mut reply, &listed);
    let idx = &reply["result"]["structuredContent"]["tool_index"];
    assert_eq!(idx["total"], 3);
    assert_eq!(
        idx["counts"],
        json!({"Work": 2, "Coordination": 0, "Review": 0, "Admin": 0, "Other": 1})
    );
    assert_eq!(idx["sets"]["Other"], json!(["custom_probe"]));
    let sum: u64 = idx["counts"]
        .as_object()
        .unwrap()
        .values()
        .map(|v| v.as_u64().unwrap())
        .sum();
    assert_eq!(sum, idx["total"].as_u64().unwrap());
}
