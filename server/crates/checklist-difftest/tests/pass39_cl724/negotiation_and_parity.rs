//! Acceptance [0]: negotiated, mixed-version, legacy, success/error, pending notes,
//! Unicode, raw exact numbers, and SSE streaming parity tests (CL-724).

use super::bench_gate;
use super::harness::{
    BuiltReply, EXPECTED_ORIGIN, LoopbackServer, ServerMode, VALID_BEARER, realistic_ticket_context,
};
use checklist_api::base::mcp::wire_format::{
    MCP_RESULT_FORMAT_HEADER, McpResultFormat, negotiate_result_format,
};
use checklist_client_transport::mcp::{PROTOCOL, post};
use reqwest::header::HeaderMap;
use serde_json::{Value, json};
use std::{sync::atomic::Ordering, time::Duration};

fn sample_pending_notes() -> Value {
    json!({
        "schema_version": 1,
        "status": "pending_pickup",
        "channel": "authenticated_tool_result",
        "items": [{
            "project_id": "proj-1",
            "message_id": "msg-1",
            "delivery_id": "del-1",
            "task_key": "CL-724",
            "kind": "note",
            "origin": "human_ui"
        }],
        "has_more": false,
        "skipped_malformed": 0,
        "count_system": 0
    })
}

async fn post_tool(server: &LoopbackServer, id: Value, name: &str, args: Value) -> Value {
    let req = server
        .client()
        .post(&server.url)
        .bearer_auth(VALID_BEARER)
        .header("origin", EXPECTED_ORIGIN);
    let params = json!({"name": name, "arguments": args});
    post(
        req,
        &id,
        "tools/call",
        &params,
        Duration::from_secs(10),
        None,
    )
    .await
    .unwrap()
}

async fn post_legacy_raw(
    server: &LoopbackServer,
    id: Value,
    name: &str,
    args: Value,
    extra_headers: &[(&str, &str)],
    accept: &str,
) -> (u16, HeaderMap, String) {
    let mut req = server
        .client()
        .post(&server.url)
        .bearer_auth(VALID_BEARER)
        .header("origin", EXPECTED_ORIGIN)
        .header("accept", accept)
        .header("mcp-protocol-version", PROTOCOL)
        .header("mcp-method", "tools/call")
        .header("mcp-name", name);
    for &(k, v) in extra_headers {
        req = req.header(k, v);
    }
    let body = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": args,
            "_meta": {"io.modelcontextprotocol/protocolVersion": PROTOCOL}
        }
    });
    let resp = req
        .header("content-type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let text = resp.text().await.unwrap();
    (status, headers, text)
}

async fn verify_parity_mode(sse: bool, notify: bool, payload: &Value, notes: &Value) {
    let raw_exact = "{\"deliveries\":[{\"message\":{\"id\":\"m-1\",\"body\":\"🦀 日本語 \\\"quoted\\\" \\\\slash\\\\\\n\\t\\u0007\",\"content\":{\"amount\":1.2300e+03}}}]}";
    let (p, n) = (payload.clone(), notes.clone());
    let server = LoopbackServer::start(ServerMode::NewServer, sse, notify, move |tool, _, fmt| {
        match tool {
            "task_context" => BuiltReply::structured(false, p.clone(), fmt),
            "with_notes" => {
                let data = json!({"task": {"key": "CL-724", "title": "Emoji 🎉"}});
                let mut b = BuiltReply::structured(false, data, fmt);
                b.pending_notes = Some(n.clone());
                b
            }
            "raw_inbox" => BuiltReply::raw(raw_exact.to_owned()),
            "domain_err" => BuiltReply::structured(
                true,
                json!({"error": {"code": "REVISION_CONFLICT", "details": {"current_revision": 4}}}),
                fmt,
            ),
            _ => BuiltReply::structured(
                true,
                json!({"error": {"code": "TOOL_UNAVAILABLE", "details": {}}}),
                fmt,
            ),
        }
    })
    .await;

    let accept = if sse {
        "text/event-stream"
    } else {
        "application/json"
    };
    for tool in ["task_context", "with_notes", "raw_inbox", "domain_err"] {
        let before_compact = server.state.wire_bytes.load(Ordering::Relaxed);
        let compact_reply = post_tool(&server, json!(11), tool, json!({})).await;
        let compact_wire = server.state.wire_bytes.load(Ordering::Relaxed) - before_compact;

        let before_legacy = server.state.wire_bytes.load(Ordering::Relaxed);
        let (status, headers, legacy_text) =
            post_legacy_raw(&server, json!(11), tool, json!({}), &[], accept).await;
        let legacy_wire = server.state.wire_bytes.load(Ordering::Relaxed) - before_legacy;
        assert_eq!(status, 200);
        assert!(headers.get(MCP_RESULT_FORMAT_HEADER).is_none());

        let legacy_json = legacy_text
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix("data: "))
            .unwrap_or(&legacy_text);
        let legacy_reply: Value = serde_json::from_str(legacy_json).unwrap();
        assert_eq!(compact_reply, legacy_reply, "tool={tool} sse={sse}");
        if tool == "task_context" {
            assert!(
                compact_wire * 2 < legacy_wire + 512,
                "compact={compact_wire} legacy={legacy_wire}"
            );
        }
    }
    assert_eq!(server.state.compact_responses.load(Ordering::Relaxed), 4);
}

#[tokio::test]
async fn negotiated_vs_legacy_client_visible_parity_across_json_and_sse() {
    let _g = bench_gate().read().await;
    let payload = realistic_ticket_context(30);
    let notes = sample_pending_notes();
    for (sse, notify) in [(false, false), (true, false), (true, true)] {
        verify_parity_mode(sse, notify, &payload, &notes).await;
    }
}

#[tokio::test]
async fn mixed_version_legacy_protocols_and_header_validation() {
    let _g = bench_gate().read().await;
    let old_server =
        LoopbackServer::start(ServerMode::OldServerLegacyOnly, false, false, |_, _, _| {
            BuiltReply::structured(
                false,
                json!({"version": "old", "ok": true}),
                McpResultFormat::LegacyDual,
            )
        })
        .await;
    let reply = post_tool(&old_server, json!(1), "task_get", json!({})).await;
    assert_eq!(
        reply["result"]["structuredContent"],
        json!({"version": "old", "ok": true})
    );
    assert_eq!(
        reply["result"]["content"][0]["text"],
        json!({"version": "old", "ok": true}).to_string()
    );
    assert_eq!(
        old_server.state.compact_responses.load(Ordering::Relaxed),
        0
    );

    let new_server = LoopbackServer::start(ServerMode::NewServer, false, false, |_, _, fmt| {
        BuiltReply::structured(false, json!({"ok": true}), fmt)
    })
    .await;
    verify_header_negotiation(&new_server).await;

    let mut legacy_hdr = axum::http::HeaderMap::new();
    legacy_hdr.insert(
        MCP_RESULT_FORMAT_HEADER,
        axum::http::HeaderValue::from_static("structured-v1"),
    );
    assert_eq!(
        negotiate_result_format(&legacy_hdr, false),
        Some(McpResultFormat::LegacyDual)
    );
    assert_eq!(
        negotiate_result_format(&legacy_hdr, true),
        Some(McpResultFormat::StructuredV1)
    );
}

async fn verify_header_negotiation(server: &LoopbackServer) {
    let (st_v2, h_v2, body_v2) = post_legacy_raw(
        server,
        json!(2),
        "task_get",
        json!({}),
        &[(MCP_RESULT_FORMAT_HEADER, "structured-v2")],
        "application/json",
    )
    .await;
    assert_eq!(st_v2, 200);
    assert!(h_v2.get(MCP_RESULT_FORMAT_HEADER).is_none());
    assert!(serde_json::from_str::<Value>(&body_v2).unwrap()["result"]["content"].is_array());

    let (st_list, h_list, body_list) = post_legacy_raw(
        server,
        json!(3),
        "task_get",
        json!({}),
        &[(MCP_RESULT_FORMAT_HEADER, "structured-v2, structured-v1")],
        "application/json",
    )
    .await;
    assert_eq!(st_list, 200);
    assert_eq!(
        h_list.get(MCP_RESULT_FORMAT_HEADER).unwrap(),
        "structured-v1"
    );
    assert!(
        serde_json::from_str::<Value>(&body_list).unwrap()["result"]
            .get("content")
            .is_none()
    );

    for bad in ["", "BAD_UPPER", "structured-v1,", "bad/token"] {
        let (st, _, _) = post_legacy_raw(
            server,
            json!(4),
            "task_get",
            json!({}),
            &[(MCP_RESULT_FORMAT_HEADER, bad)],
            "application/json",
        )
        .await;
        assert_eq!(st, 400, "bad header {bad:?}");
    }
    let dup = [
        (MCP_RESULT_FORMAT_HEADER, "structured-v1"),
        (MCP_RESULT_FORMAT_HEADER, "structured-v1"),
    ];
    let (st_dup, _, _) = post_legacy_raw(
        server,
        json!(5),
        "task_get",
        json!({}),
        &dup,
        "application/json",
    )
    .await;
    assert_eq!(st_dup, 400);
}

#[test]
fn compact_decoration_never_inserts_null_content_and_round_trips() {
    let cases = [
        ("my_work", true, false, false, json!({"tasks": []})),
        (
            "work_claim",
            false,
            false,
            true,
            json!({"command_id": "cmd-1", "command_outcome": "succeeded", "data": {"id": "a-1"}}),
        ),
        (
            "triage_orchestrate",
            true,
            true,
            false,
            json!({"error": {"code": "NOT_FOUND", "details": {"field": "triage_id"}}}),
        ),
        (
            "work_claim",
            false,
            true,
            false,
            json!({"command_id": "cmd-2", "command_outcome": "rejected", "error": {"code": "REVISION_CONFLICT", "details": {"current_revision": 3}}}),
        ),
    ];
    for (i, case) in cases.into_iter().enumerate() {
        assert_compact_decorated_round_trip(json!(i + 1), case);
    }
}

fn assert_compact_decorated_round_trip(id: Value, case: (&str, bool, bool, bool, Value)) {
    use checklist_api::base::mcp::{
        recovery::{CallHint, decorate_with},
        wire_format::{encode_mcp_output, maybe_compact_tool_result},
    };
    use checklist_domain::{
        error_recovery::{intent_policy, write_outcome},
        mcp_result_format::{PUBLIC_MCP_REPLY_BYTES, WireFormat, decode_mcp_response},
    };
    let (tool, read_only, is_err, applied, data) = case;
    let args = json!({"project_id": "proj-1", "task_id": "CL-724"});
    let hint = CallHint {
        tool,
        read_only,
        args: &args,
    };
    let classify = |code: Option<&str>, out: Option<&str>, det: &Value, err: bool, has_id: bool| {
        let w = write_outcome(code, out, det, err);
        let (retry, pol) = intent_policy(code.unwrap_or("OPERATION_ACCEPTED"), w, det, has_id);
        (json!(w), retry, json!(pol))
    };
    let mut compact =
        maybe_compact_tool_result(is_err, data.clone(), McpResultFormat::StructuredV1);
    let mut legacy = maybe_compact_tool_result(is_err, data, McpResultFormat::LegacyDual);
    decorate_with(&mut compact, &hint, applied, classify);
    decorate_with(&mut legacy, &hint, applied, classify);
    assert!(
        compact.get("content").is_none(),
        "{tool} (err={is_err}) must not gain content:null after decorate_with"
    );
    let compact_wire = encode_mcp_output(
        &id,
        (false, McpResultFormat::StructuredV1),
        true,
        &mut compact,
        None,
        PUBLIC_MCP_REPLY_BYTES,
    )
    .unwrap();
    let legacy_wire = encode_mcp_output(
        &id,
        (false, McpResultFormat::LegacyDual),
        true,
        &mut legacy,
        None,
        PUBLIC_MCP_REPLY_BYTES,
    )
    .unwrap();
    let decoded =
        decode_mcp_response(&id, compact_wire.as_bytes(), WireFormat::StructuredV1, 0).unwrap();
    let expected: Value = serde_json::from_str(&legacy_wire).unwrap();
    assert_eq!(decoded, expected, "round-trip mismatch for {tool}");
}
