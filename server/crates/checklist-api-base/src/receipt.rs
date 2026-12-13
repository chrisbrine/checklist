//! Bounded receipt projections and explained receipt refusals (CL-610).
//!
//! A committed command's receipt is projected after its transaction. A
//! failure in that projection must never look like an unexplained refusal:
//! every `RECEIPT_UNAVAILABLE` names its reason, whether a retry can help and
//! where the caller can read the changed records instead.

use crate::limits::{KIB, ORDINARY_OUTPUT_BYTES};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io};

mod explain;
pub use explain::{
    ReceiptFault, ReceiptKind, explain_details, explained_receipt, receipt_details, receipt_refusal,
};

/// Largest settled batch result one receipt reply carries. MCP sends the data
/// and a quoted text copy, and quoting at most doubles it, so three copies and
/// the envelope fit one ordinary output projection without the shared reserve.
pub const BATCH_RECEIPT_BYTES: usize = (ORDINARY_OUTPUT_BYTES - 64 * KIB) / 3;

/// A batch member field larger than this leaves a bounded batch receipt.
const BATCH_MEMBER_FIELD_BYTES: usize = 512;

/// Reads that still return every omitted batch member detail.
pub fn batch_read_with() -> Value {
    json!([{"tool":"batch_get","returns":"member_outcomes"},
        {"tool":"task_context","detail_level":"full","returns":"recorded_verdict"}])
}

const BULK_DETAIL_FIELDS: [&str; 5] = [
    "before",
    "after",
    "before_triages",
    "after_triages",
    "progress",
];

pub fn is_bulk_receipt(value: &Value) -> bool {
    matches!(
        value["data"]["kind"].as_str(),
        Some("task_bulk_edit" | "task_bulk_undo")
    )
}

pub fn bulk_wire(mut value: Value, budget: usize) -> String {
    let encoded = value.to_string();
    if encoded.len() <= budget {
        return encoded;
    }
    drop(encoded);
    // Undo reads the original journal payload. A wire response over the
    // transport budget still carries each applied row and its exact revision.
    let rows = value["data"]["rows"].as_array_mut().into_iter().flatten();
    for row in rows.filter_map(Value::as_object_mut) {
        row.retain(|field, _| !BULK_DETAIL_FIELDS.contains(&field.as_str()));
    }
    value.to_string()
}

/// Bound a settled batch receipt in place and report whether it fits `budget`.
///
/// Each member keeps its small identity and outcome fields. A larger field
/// leaves the reply and is named in the member's `omitted_fields`;
/// `data.result_bounded` names every omitted field and where to read it.
pub fn bound_batch_receipt(value: &mut Value, budget: usize) -> bool {
    if encoded_len(value) <= budget {
        return true;
    }
    let Some(results) = value["data"]["results"].as_array_mut() else {
        return false;
    };
    let mut omitted = BTreeSet::new();
    for member in results.iter_mut().filter_map(Value::as_object_mut) {
        let large: Vec<String> = member
            .iter()
            .filter(|(_, field)| encoded_len(field) > BATCH_MEMBER_FIELD_BYTES)
            .map(|(name, _)| name.clone())
            .collect();
        for name in &large {
            member.remove(name);
        }
        if !large.is_empty() {
            member.insert("omitted_fields".into(), json!(large));
        }
        omitted.extend(large);
    }
    value["data"]["result_bounded"] = json!({
        "reason":"result_too_large","budget_bytes":budget,
        "omitted_fields":omitted,"read_with":batch_read_with(),
    });
    encoded_len(value) <= budget
}

/// Bound any settled receipt for one reply; only batch results can shrink.
pub fn bound_receipt(value: &mut Value) -> bool {
    !is_batch_receipt(value) || bound_batch_receipt(value, BATCH_RECEIPT_BYTES)
}

/// Whether a settled receipt holds a per-member batch result.
pub fn is_batch_receipt(value: &Value) -> bool {
    value["data"]["batch_id"].is_string() && value["data"]["results"].is_array()
}

fn encoded_len(value: &Value) -> usize {
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_or(usize::MAX, |()| count.0)
}

/// Counts encoded JSON bytes without buffering them.
struct Count(usize);

impl io::Write for Count {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0 += bytes.len();
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
