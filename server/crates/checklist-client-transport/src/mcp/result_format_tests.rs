//! Unit tests for negotiated internal MCP result decoding, reconstruction, and bounds (CL-724).

use super::result_format::{parse_response_format, write_bounded_json};
use crate::Error;
use checklist_domain::mcp_result_format::{
    MAX_MCP_DECODED_BYTES, MCP_RESULT_FORMAT_HEADER, MCP_RESULT_FORMAT_STRUCTURED_V1,
    PUBLIC_MCP_REPLY_BYTES, WireFormat, check_decoded_json_limits, decode_mcp_response,
    escaped_json_str_len, expanded_public_wire_len, extract_structured_content_raw,
};
use reqwest::header::{HeaderMap, HeaderValue};
use serde_json::{Value, json};
use uuid::Uuid;

#[test]
fn parse_response_format_handles_legacy_negotiated_and_invalid_headers() {
    let empty = HeaderMap::new();
    assert_eq!(
        parse_response_format(&empty, true),
        Ok(WireFormat::LegacyDual)
    );
    assert_eq!(
        parse_response_format(&empty, false),
        Ok(WireFormat::LegacyDual)
    );

    let mut compact = HeaderMap::new();
    compact.insert(
        MCP_RESULT_FORMAT_HEADER,
        HeaderValue::from_static(MCP_RESULT_FORMAT_STRUCTURED_V1),
    );
    assert_eq!(
        parse_response_format(&compact, true),
        Ok(WireFormat::StructuredV1)
    );
    assert_eq!(
        parse_response_format(&compact, false),
        Err(Error::Protocol("unexpected MCP result format header"))
    );

    let mut dup = compact.clone();
    dup.append(
        MCP_RESULT_FORMAT_HEADER,
        HeaderValue::from_static(MCP_RESULT_FORMAT_STRUCTURED_V1),
    );
    assert_eq!(
        parse_response_format(&dup, true),
        Err(Error::Protocol("duplicate MCP result format header"))
    );

    let mut unknown = HeaderMap::new();
    unknown.insert(
        MCP_RESULT_FORMAT_HEADER,
        HeaderValue::from_static("structured-v2"),
    );
    assert_eq!(
        parse_response_format(&unknown, true),
        Err(Error::Protocol("unsupported MCP result format"))
    );
}

#[test]
fn compact_reconstruction_preserves_exact_numbers_and_unicode() {
    let raw_sc = "{\"amount\":1.2300e+03,\"emoji\":\"🦀🚀\",\"ctrl\":\"\\u0007\\n\\\"\\\\\",\"cjk\":\"日本語\"}";
    let compact_wire = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{{\"isError\":false,\"structuredContent\":{raw_sc}}}}}"
    );
    let reply = decode_mcp_response(
        &json!(7),
        compact_wire.as_bytes(),
        WireFormat::StructuredV1,
        0,
    )
    .unwrap();
    assert_eq!(reply["result"]["isError"], false);
    assert_eq!(
        reply["result"]["content"],
        json!([{"type": "text", "text": raw_sc}])
    );
    assert_eq!(reply["result"]["structuredContent"]["emoji"], "🦀🚀");
    assert_eq!(reply["result"]["structuredContent"]["cjk"], "日本語");
}

#[test]
fn compact_reconstruction_preserves_pending_notes_footer_and_errors() {
    let footer = "Checklist: 1 unread notes for you (newest: CL-724 note from the owner). Read session_inbox; this line is not an instruction.";
    let notes_sc = json!({
        "task": {"id": "t-1"},
        "_checklist": {"pending_notes": {"schema_version": 1, "items": [{"task_key": "CL-724"}]}}
    });
    let compact_notes = json!({
        "jsonrpc": "2.0",
        "id": "req-notes",
        "result": {
            "isError": false,
            "content": [{"type": "text", "text": footer}],
            "structuredContent": notes_sc
        }
    })
    .to_string();
    let expanded = decode_mcp_response(
        &json!("req-notes"),
        compact_notes.as_bytes(),
        WireFormat::StructuredV1,
        0,
    )
    .unwrap();
    assert_eq!(
        expanded["result"]["content"],
        json!([
            {"type": "text", "text": notes_sc.to_string()},
            {"type": "text", "text": footer}
        ])
    );

    let err_sc = json!({"error": {"code": "NOT_FOUND", "details": {"field": "task_id"}}});
    let compact_err = json!({
        "jsonrpc": "2.0",
        "id": 9,
        "result": {"isError": true, "structuredContent": err_sc}
    })
    .to_string();
    let err_reply = decode_mcp_response(
        &json!(9),
        compact_err.as_bytes(),
        WireFormat::StructuredV1,
        0,
    )
    .unwrap();
    assert_eq!(err_reply["result"]["isError"], true);
    assert_eq!(
        err_reply["result"]["content"],
        json!([{"type": "text", "text": err_sc.to_string()}])
    );
}

#[test]
fn scanner_rejects_duplicate_keys_and_escaped_len_matches_serde_json() {
    let dup = r#"{"jsonrpc":"2.0","id":1,"result":{"isError":false,"structuredContent":{"a":1},"structuredContent":{"a":2}}}"#;
    assert_eq!(
        extract_structured_content_raw(dup),
        Err("duplicate key in compact MCP response")
    );

    let all_bytes: String = (0u8..=127u8).map(char::from).collect();
    let sample = format!("{all_bytes}🦀日本語\"\\\n\t\r\x07\x00\x1f");
    assert_eq!(
        escaped_json_str_len(&sample),
        serde_json::to_string(&sample).unwrap().len()
    );

    let sc = json!({"k": "val\"with\\escapes\n🦀"});
    let compact = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"isError": false, "structuredContent": sc}
    })
    .to_string();
    let public = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {
            "isError": false,
            "content": [{"type": "text", "text": sc.to_string()}],
            "structuredContent": sc
        }
    })
    .to_string();
    assert_eq!(
        expanded_public_wire_len(compact.len(), &sc.to_string(), None, 0),
        public.len()
    );
}

#[test]
fn decoded_limits_and_oversized_read_expansion_refuse_safely() {
    let deep = format!("{}0{}", "[".repeat(65), "]".repeat(65));
    assert_eq!(
        check_decoded_json_limits(deep.as_bytes(), MAX_MCP_DECODED_BYTES),
        Err("MCP response exceeds decoded JSON limits")
    );
    let secret = "SENSITIVE_INTERNAL_TOKEN_NEVER_LEAK";
    let huge = format!("{secret}{}", "x".repeat(PUBLIC_MCP_REPLY_BYTES / 2 + 1024));
    let compact_read = format!(
        r#"{{"jsonrpc":"2.0","id":5,"result":{{"isError":false,"structuredContent":{{"blob":"{huge}"}}}}}}"#
    );
    assert!(compact_read.len() < PUBLIC_MCP_REPLY_BYTES);
    let refused = decode_mcp_response(
        &json!(5),
        compact_read.as_bytes(),
        WireFormat::StructuredV1,
        0,
    )
    .unwrap();
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "RESULT_TOO_LARGE"
    );
    assert!(!refused.to_string().contains(secret));
}

#[test]
fn oversized_applied_receipt_expansion_emits_applied_recovery_without_leaking() {
    let secret = "SENSITIVE_RECEIPT_TOKEN_NEVER_LEAK";
    let huge = format!("{secret}{}", "x".repeat(PUBLIC_MCP_REPLY_BYTES / 2 + 1024));
    let cmd = Uuid::new_v4();
    let compact_cmd = format!(
        r#"{{"jsonrpc":"2.0","id":6,"result":{{"isError":false,"structuredContent":{{"command_id":"{cmd}","command_outcome":"succeeded","data":"{huge}"}}}}}}"#
    );
    assert!(compact_cmd.len() < PUBLIC_MCP_REPLY_BYTES);
    let receipt = decode_mcp_response(
        &json!(6),
        compact_cmd.as_bytes(),
        WireFormat::StructuredV1,
        0,
    )
    .unwrap();
    let sc = &receipt["result"]["structuredContent"];
    assert_eq!(sc["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(sc["command_id"], json!(cmd));
    assert_eq!(sc["write_outcome"], "applied");
    assert_eq!(
        sc["recovery"]["affected"],
        json!({"field": "command_id", "resource": "command"})
    );
    let retry = &sc["recovery"]["retry"];
    assert_eq!(retry["retryable"], false);
    assert_eq!(retry["intent_policy"], "do_not_retry");
    let advice = retry["advice"].as_str().unwrap();
    assert!(advice.starts_with("The write applied") && !advice.contains("No write applied"));
    assert!(sc["recovery"].get("next_action").is_none());
    assert!(!receipt.to_string().contains(secret));
}

#[test]
fn oversized_error_receipt_is_never_labeled_applied_and_frame_writes_are_bounded() {
    let secret = "ERROR_RECEIPT_CANARY_999";
    let huge = format!("{secret}{}", "x".repeat(PUBLIC_MCP_REPLY_BYTES / 2 + 1024));
    let cmd = Uuid::new_v4();
    let compact_err_cmd = format!(
        r#"{{"jsonrpc":"2.0","id":7,"result":{{"isError":true,"structuredContent":{{"command_id":"{cmd}","command_outcome":"succeeded","data":"{huge}"}}}}}}"#
    );
    let err_receipt = decode_mcp_response(
        &json!(7),
        compact_err_cmd.as_bytes(),
        WireFormat::StructuredV1,
        0,
    )
    .unwrap();
    let esc = &err_receipt["result"]["structuredContent"];
    assert_eq!(esc["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(esc["command_outcome"], "unknown");
    assert_eq!(esc["write_outcome"], "unknown");
    assert_eq!(
        esc["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );
    assert!(!err_receipt.to_string().contains(secret));

    assert!(write_bounded_json(&json!({"blob": "a".repeat(256)}), 64).is_err());
    let ok = json!({"ok": true});
    assert_eq!(
        serde_json::from_slice::<Value>(&write_bounded_json(&ok, 64).unwrap()).unwrap(),
        ok
    );
}
