use super::{
    McpResultFormat, WireEncodeError, encode_bounded_refusal_budgeted, encode_mcp_output_budgeted,
};
use crate::framing::{FrameBudget, PROJECTION_CHUNK_BYTES};
use crate::limits::TRANSIENT_BYTES;
use serde_json::json;

#[test]
fn limited_writer_charges_frame_budget_and_releases_permits() {
    let budget = FrameBudget::default();
    let held = budget
        .reserve(TRANSIENT_BYTES - PROJECTION_CHUNK_BYTES)
        .expect("reserve almost full transient budget");
    let mut big = json!({
        "isError": false,
        "structuredContent": {"blob": "x".repeat(PROJECTION_CHUNK_BYTES * 2)}
    });
    let busy = encode_mcp_output_budgeted(
        &json!(1),
        (false, McpResultFormat::StructuredV1),
        true,
        &mut big,
        None,
        (1024 * 1024, Some(&budget)),
    );
    assert!(matches!(busy, Err(WireEncodeError::Busy)));
    let probe = budget
        .reserve(PROJECTION_CHUNK_BYTES)
        .expect("busy encode must release partial budget permits");
    drop(probe);
    drop(held);

    let mut medium = json!({
        "isError": false,
        "structuredContent": {"blob": "y".repeat(PROJECTION_CHUNK_BYTES * 2)}
    });
    let encoded = encode_mcp_output_budgeted(
        &json!(2),
        (false, McpResultFormat::StructuredV1),
        true,
        &mut medium,
        None,
        (1024 * 1024, Some(&budget)),
    )
    .expect("encode with available budget");
    assert!(encoded.permit.is_some());
    assert!(budget.reserve(TRANSIENT_BYTES).is_err());
    drop(encoded);
    let full = budget
        .reserve(TRANSIENT_BYTES)
        .expect("dropping ChargedWire must release permits");
    drop(full);
}

#[test]
fn limited_writer_enforces_max_bytes_and_refusal_stays_bounded() {
    let budget = FrameBudget::default();
    let mut value = json!({"payload": "z".repeat(4096)});
    let err = encode_mcp_output_budgeted(
        &json!(3),
        (false, McpResultFormat::LegacyDual),
        false,
        &mut value,
        None,
        (512, Some(&budget)),
    );
    assert!(matches!(err, Err(WireEncodeError::TooLarge)));
    assert!(budget.reserve(TRANSIENT_BYTES).is_ok());

    let held = budget.reserve(TRANSIENT_BYTES).expect("saturate budget");
    let refusal = encode_bounded_refusal_budgeted(
        &json!(4),
        (false, McpResultFormat::StructuredV1),
        json!({"isError": true, "structuredContent": {"code": "RESPONSE_TOO_LARGE"}}),
        Some(&budget),
    );
    assert!(refusal.text.contains("RESPONSE_TOO_LARGE"));
    assert!(refusal.permit.is_none());
    drop(held);
}
