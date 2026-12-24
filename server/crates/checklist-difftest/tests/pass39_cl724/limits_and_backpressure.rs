//! Acceptance [1]: authorization, redaction, decoded/expanded size limits,
//! `FrameBudget` memory charging, and backpressure through final serialization (CL-724).

use super::bench_gate;
use super::harness::{BuiltReply, EXPECTED_ORIGIN, LoopbackServer, ServerMode, VALID_BEARER};
use checklist_api::base::limits::TRANSIENT_BYTES;
use checklist_api_registry::registry::BOUNDED_RAW_BYTES;
use checklist_client_transport::{
    Error, FRAME_BYTES,
    frames::{decode_frame, write_frame},
    mcp::post,
};
use serde_json::{Value, json};
use std::{sync::atomic::Ordering, time::Duration};
use uuid::Uuid;

async fn call_with_auth(
    server: &LoopbackServer,
    bearer: &str,
    origin: &str,
    tool: &str,
) -> Result<Value, Error> {
    let req = server
        .client()
        .post(&server.url)
        .bearer_auth(bearer)
        .header("origin", origin);
    post(
        req,
        &json!(1),
        "tools/call",
        &json!({"name": tool, "arguments": {}}),
        Duration::from_secs(15),
        None,
    )
    .await
}

#[tokio::test]
async fn authorization_and_egress_fencing_apply_identically_to_compact_replies() {
    let _g = bench_gate().read().await;
    let server = LoopbackServer::start(ServerMode::NewServer, false, false, |_, _, fmt| {
        BuiltReply::structured(false, json!({"secret": "authorized-only"}), fmt)
    })
    .await;

    assert_eq!(
        call_with_auth(&server, "agent.access.wrong", EXPECTED_ORIGIN, "task_get").await,
        Err(Error::Http(reqwest::StatusCode::UNAUTHORIZED))
    );
    assert_eq!(
        call_with_auth(&server, VALID_BEARER, "https://evil.example", "task_get").await,
        Err(Error::Http(reqwest::StatusCode::FORBIDDEN))
    );
    server.state.authority_ok.store(false, Ordering::SeqCst);
    assert_eq!(
        call_with_auth(&server, VALID_BEARER, EXPECTED_ORIGIN, "task_get").await,
        Err(Error::Http(reqwest::StatusCode::SERVICE_UNAVAILABLE))
    );
    server.state.authority_ok.store(true, Ordering::SeqCst);
    let ok = call_with_auth(&server, VALID_BEARER, EXPECTED_ORIGIN, "task_get")
        .await
        .unwrap();
    assert_eq!(
        ok["result"]["structuredContent"]["secret"],
        "authorized-only"
    );
}

fn oversized_reply(
    tool: &str,
    read_blob: &str,
    escape_blob: &str,
    cmd_id: &str,
    fmt: checklist_api::base::mcp::wire_format::McpResultFormat,
) -> BuiltReply {
    match tool {
        "oversized_read" => BuiltReply::structured(false, json!({"blob": read_blob}), fmt),
        "oversized_escape_raw" => BuiltReply::raw(format!("{{\"body\":\"{escape_blob}\"}}")),
        "oversized_receipt" => {
            let data =
                json!({"command_id": cmd_id, "command_outcome": "succeeded", "data": read_blob});
            let mut b = BuiltReply::structured(false, data, fmt);
            b.receipt_id = Some(cmd_id.to_owned());
            b.applied = true;
            b
        }
        _ => BuiltReply::structured(false, json!({"ok": true}), fmt),
    }
}

#[tokio::test]
async fn server_refuses_compact_payloads_whose_expanded_public_reply_exceeds_16_mib() {
    let _g = bench_gate().read().await;
    let secret = "SERVER_REDACT_CANARY_98765";
    let cmd_id = Uuid::new_v4().to_string();
    let cmd_clone = cmd_id.clone();
    let read_blob = format!("{secret}{}", "a".repeat(BOUNDED_RAW_BYTES / 2 + 65_536));
    let escape_blob = format!("{secret}{}", "\\u0007".repeat(BOUNDED_RAW_BYTES / 10));
    let server = LoopbackServer::start(ServerMode::NewServer, false, false, move |tool, _, fmt| {
        oversized_reply(tool, &read_blob, &escape_blob, &cmd_clone, fmt)
    })
    .await;

    let read_err = call_with_auth(&server, VALID_BEARER, EXPECTED_ORIGIN, "oversized_read")
        .await
        .unwrap();
    assert_eq!(read_err["result"]["isError"], true);
    assert_eq!(
        read_err["result"]["structuredContent"]["error"]["code"],
        "RESULT_TOO_LARGE"
    );
    assert!(!read_err.to_string().contains(secret));

    let raw_err = call_with_auth(
        &server,
        VALID_BEARER,
        EXPECTED_ORIGIN,
        "oversized_escape_raw",
    )
    .await
    .unwrap();
    assert_eq!(
        raw_err["result"]["structuredContent"]["error"]["code"],
        "RESULT_TOO_LARGE"
    );
    assert!(!raw_err.to_string().contains(secret));

    let receipt_err = call_with_auth(&server, VALID_BEARER, EXPECTED_ORIGIN, "oversized_receipt")
        .await
        .unwrap();
    let sc = &receipt_err["result"]["structuredContent"];
    assert_eq!(sc["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(sc["command_id"], cmd_id);
    assert_eq!(sc["write_outcome"], "applied");
    assert!(!receipt_err.to_string().contains(secret));
}

#[tokio::test]
async fn client_boundary_safely_refuses_oversized_compact_expansion_and_frame_bombs() {
    let _g = bench_gate().read().await;
    let secret = "CLIENT_BOUNDARY_CANARY_54321";
    let cmd = Uuid::new_v4().to_string();
    let cmd_clone = cmd.clone();
    let blob = format!("{secret}{}", "q".repeat(BOUNDED_RAW_BYTES / 2 + 131_072));
    // Bypass server's expanded check to simulate an oversized compact wire frame hitting client boundary.
    let server = LoopbackServer::start(
        ServerMode::BypassServerExpandedCheck,
        false,
        false,
        move |tool, _, fmt| match tool {
            "big_read" => BuiltReply::structured(false, json!({"blob": blob.clone()}), fmt),
            _ => BuiltReply::structured(
                false,
                json!({"command_id": cmd_clone, "command_outcome": "succeeded", "data": blob.clone()}),
                fmt,
            ),
        },
    )
    .await;

    let read_refusal = call_with_auth(&server, VALID_BEARER, EXPECTED_ORIGIN, "big_read")
        .await
        .unwrap();
    assert_eq!(read_refusal["result"]["isError"], true);
    assert_eq!(
        read_refusal["result"]["structuredContent"]["error"]["code"],
        "RESULT_TOO_LARGE"
    );
    assert!(!read_refusal.to_string().contains(secret));

    let receipt_refusal = call_with_auth(&server, VALID_BEARER, EXPECTED_ORIGIN, "big_write")
        .await
        .unwrap();
    let sc = &receipt_refusal["result"]["structuredContent"];
    assert_eq!(sc["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(sc["command_id"], cmd);
    assert_eq!(sc["write_outcome"], "applied");
    assert_eq!(
        sc["recovery"]["affected"],
        json!({"field": "command_id", "resource": "command"})
    );
    assert_eq!(sc["recovery"]["retry"]["retryable"], false);
    assert_eq!(sc["recovery"]["retry"]["intent_policy"], "do_not_retry");
    let advice = sc["recovery"]["retry"]["advice"].as_str().unwrap();
    assert!(advice.contains("Do not resend command_id"), "{advice}");
    assert!(!advice.contains("No write applied"), "{advice}");
    assert!(sc["recovery"].get("next_action").is_none());
    assert!(!receipt_refusal.to_string().contains(secret));

    // Local Unix-socket framing enforces decoded depth limit and bounded write limit.
    let deep = format!("{}0{}", "[".repeat(65), "]".repeat(65));
    assert!(decode_frame(deep.as_bytes()).is_err());
    let mut sink = Vec::new();
    let over_frame = json!({"blob": "z".repeat(FRAME_BYTES + 64)});
    assert!(write_frame(&mut sink, &over_frame).await.is_err());
    assert!(sink.is_empty());
}

fn pressure_reply(
    cmd: &str,
    tool: &str,
    fmt: checklist_api::base::mcp::wire_format::McpResultFormat,
) -> BuiltReply {
    if tool == "receipt_under_pressure" {
        let data = json!({"command_id": cmd, "command_outcome": "succeeded", "data": {"ok": true}});
        let mut b = BuiltReply::structured(false, data, fmt);
        b.receipt_id = Some(cmd.to_owned());
        b.applied = true;
        return b;
    }
    BuiltReply::structured(false, json!({"payload": "x".repeat(64 * 1024)}), fmt)
}

#[tokio::test]
async fn frame_budget_enforces_memory_charging_and_429_backpressure_on_compact_replies() {
    let _g = bench_gate().read().await;
    let cmd = Uuid::new_v4().to_string();
    let cmd_clone = cmd.clone();
    let server = LoopbackServer::start(ServerMode::NewServer, false, false, move |tool, _, fmt| {
        pressure_reply(&cmd_clone, tool, fmt)
    })
    .await;

    let held = server.state.budget.reserve(TRANSIENT_BYTES - 1024).unwrap();
    let read_busy = call_with_auth(
        &server,
        VALID_BEARER,
        EXPECTED_ORIGIN,
        "read_under_pressure",
    )
    .await;
    assert_eq!(
        read_busy,
        Err(Error::Http(reqwest::StatusCode::TOO_MANY_REQUESTS))
    );
    assert!(server.state.backpressure_429s.load(Ordering::Relaxed) >= 1);

    let busy = call_with_auth(
        &server,
        VALID_BEARER,
        EXPECTED_ORIGIN,
        "receipt_under_pressure",
    )
    .await
    .unwrap();
    let sc = &busy["result"]["structuredContent"];
    assert_eq!(sc["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(sc["command_id"], cmd);
    assert_eq!(sc["error"]["details"]["reason"], "projection_busy");
    assert_eq!(sc["error"]["details"]["retryable"], true);

    drop(held);
    let ok = call_with_auth(
        &server,
        VALID_BEARER,
        EXPECTED_ORIGIN,
        "read_under_pressure",
    )
    .await
    .unwrap();
    assert_eq!(
        ok["result"]["structuredContent"]["payload"]
            .as_str()
            .unwrap()
            .len(),
        65_536
    );
}
