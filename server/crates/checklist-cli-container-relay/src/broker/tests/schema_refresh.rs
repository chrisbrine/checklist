//! CL-568: a schema-only catalog change reaches the client. The regression case is
//! `work_submit` gaining `source_capture.sha256`: a channel that listed the stored
//! (older) catalog marks the enrolling reply, lists the current schema again, keeps
//! the review evidence-reference variants intact, and guides a client that lists only
//! once (Codex) through `service_info` until it lists again.

use super::list_changes::marked;
use super::*;
use crate::catalog::tests::Dir;

/// `work_submit` as published before (capture ID only) or since the native digest.
fn work_submit(digest: bool) -> Value {
    let mut capture = json!({"properties":{"capture_id":{"minLength":1,"type":"string"}},
        "required":["capture_id"],"type":"object"});
    if digest {
        capture["properties"]["sha256"] = json!({"pattern":"^[a-f0-9]{64}$","type":"string"});
    }
    json!({"name":"work_submit","annotations":{"readOnlyHint":false},"inputSchema":{
        "type":"object","properties":{"evidence_manifest":{"type":"object",
            "properties":{"source_capture":capture}}}}})
}

/// `review_record` with the three evidence-reference variants that a verdict cites.
fn review_record() -> Value {
    let variant = |field: &str| {
        json!({"properties":{field:{"type":"string"},"sha256":{"type":"string"}},
            "required":[field,"sha256"],"type":"object"})
    };
    let refs = json!({"items":{"oneOf":[variant("artifact_id"), variant("source_capture_id"),
        {"properties":{"decision_sha256":{"type":"string"}},"required":["decision_sha256"],"type":"object"}]},
        "type":"array"});
    json!({"name":"review_record","annotations":{"readOnlyHint":false},
        "inputSchema":{"type":"object","properties":{"evidence_refs":refs}}})
}

fn listed<'a>(reply: &'a Value, name: &str) -> &'a Value {
    let tools = reply["result"]["tools"].as_array().unwrap();
    tools.iter().find(|tool| tool["name"] == name).unwrap()
}

fn capture_fields(reply: &Value) -> Vec<&str> {
    let schema = &listed(reply, "work_submit")["inputSchema"]["properties"]["evidence_manifest"];
    let fields = schema["properties"]["source_capture"]["properties"].as_object();
    fields.unwrap().keys().map(String::as_str).collect()
}

/// List, enroll with a `service_info` call, and list again.
fn list_call_list() -> Vec<Value> {
    vec![
        request(1, "tools/list", None),
        request(2, "tools/call", Some(A)),
        request(3, "tools/list", None),
    ]
}

fn refreshed_host() -> Fake {
    Fake {
        stored: vec![review_record(), work_submit(false)],
        discovered: Some(vec![review_record(), work_submit(true)]),
        ..Fake::default()
    }
}

#[tokio::test]
async fn a_schema_only_change_marks_the_enrolling_reply_and_lists_the_digest() {
    let mut host = refreshed_host();
    let requests = list_call_list();
    let replies = drive(&mut host, requests).await;
    assert_eq!(names(&replies[0]), names(&replies[2]), "same tool names");
    assert_eq!(capture_fields(&replies[0]), ["capture_id"]);
    assert!(
        marked(&replies[1]),
        "a changed definition alone marks the reply"
    );
    assert_eq!(capture_fields(&replies[2]), ["capture_id", "sha256"]);
    assert_eq!(listed(&replies[2], "work_submit"), &work_submit(true));
    assert_eq!(listed(&replies[2], "review_record"), &review_record());
}

#[tokio::test]
async fn service_info_guides_a_client_until_it_lists_the_current_declarations() {
    let mut host = refreshed_host();
    let requests = vec![
        request(1, "tools/list", None),
        request(2, "tools/call", Some(A)),
        request(3, "tools/call", Some(A)),
        request(4, "tools/list", None),
        request(5, "tools/call", Some(A)),
    ];
    let replies = drive(&mut host, requests).await;
    for stale in [&replies[1], &replies[2]] {
        let guidance = &stale["result"]["structuredContent"]["tool_catalog"];
        assert_eq!(guidance["current"], false, "{stale}");
        assert_eq!(guidance["changed_tools"], json!(["work_submit"]));
        let next = guidance["next_step"].as_str().unwrap();
        assert!(next.contains("start a new conversation"), "{next}");
    }
    let listed_again = &replies[4]["result"]["structuredContent"];
    assert!(listed_again.get("tool_catalog").is_none(), "{listed_again}");
}

#[tokio::test]
async fn a_current_list_gets_no_guidance_and_no_mark() {
    let mut host = Fake {
        stored: vec![review_record(), work_submit(true)],
        discovered: Some(vec![review_record(), work_submit(true)]),
        ..Fake::default()
    };
    let requests = vec![
        request(1, "tools/list", None),
        request(2, "tools/call", Some(A)),
    ];
    let replies = drive(&mut host, requests).await;
    assert!(!marked(&replies[1]));
    assert!(
        replies[1]["result"]["structuredContent"]
            .get("tool_catalog")
            .is_none()
    );
}

/// After a refresh the retained catalog keeps the digest and the review variants and
/// drops a disabled tool and an ignored compatibility field.
#[tokio::test]
async fn a_refresh_retains_the_current_schema_and_drops_removed_tools_and_fields() {
    let dir = Dir::new();
    let old_read = json!({"name":"task_get","annotations":{"readOnlyHint":true},"inputSchema":{
        "type":"object","properties":{"task_id":{"type":"string"},
            "command_id":{"deprecated":true,"type":"string"}}}});
    let new_read = json!({"name":"task_get","annotations":{"readOnlyHint":true},"inputSchema":{
        "type":"object","properties":{"task_id":{"type":"string"}}}});
    let disabled = json!({"name":"agent_message_send","annotations":{"readOnlyHint":false}});
    let current = vec![review_record(), new_read, work_submit(true)];
    let mut host = Fake {
        stored: vec![disabled, review_record(), old_read, work_submit(false)],
        discovered: Some(current.clone()),
        catalogs: Some(Catalogs::open(&dir.0, dir.uid())),
        ..Fake::default()
    };
    let requests = list_call_list();
    let replies = drive(&mut host, requests).await;
    assert!(names(&replies[0]).contains(&"agent_message_send"));
    assert!(marked(&replies[1]));
    let guidance = &replies[1]["result"]["structuredContent"]["tool_catalog"];
    assert_eq!(
        guidance["changed_tools"],
        json!(["agent_message_send", "task_get", "work_submit"])
    );
    assert_eq!(
        names(&replies[2]),
        ["service_info", "review_record", "task_get", "work_submit"]
    );
    let retained = Catalogs::open(&dir.0, dir.uid()).get(WORKSPACE);
    assert_eq!(retained.as_ref(), current.as_slice());
}

/// A client of an approved older shim still declares a read's ignored `command_id` and
/// `expected_revision`; after the refresh its call reaches the service unchanged, which
/// accepts and ignores them (CL-638).
#[tokio::test]
async fn a_call_with_ignored_compatibility_fields_is_forwarded_unchanged() {
    let mut host = refreshed_host();
    let arguments = json!({"task_id":"CL-1","command_id":A,"expected_revision":3});
    let mut call = request(2, "tools/call", Some(A));
    call["params"]["name"] = json!("task_get");
    call["params"]["arguments"] = arguments.clone();
    let replies = drive(&mut host, vec![request(1, "tools/list", None), call]).await;
    assert_eq!(replies[1]["result"]["conversation"], A);
    assert_eq!(host.forwarded, [arguments]);
}
