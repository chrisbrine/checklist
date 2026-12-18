//! Wire error enrichment for attachment reads and unavailable transfers.

use crate::receipt::{ReceiptFault, ReceiptKind, explain_details};
use axum::http::StatusCode;
use serde_json::{Map, Value, json};

pub struct ReadSelector<'a> {
    pub attachment_id: &'a str,
    pub representation: &'static str,
    pub object_version: Option<i64>,
    pub expected_revision: Option<i64>,
    pub offset: Option<u64>,
    pub length: Option<u64>,
}

impl ReadSelector<'_> {
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("attachment_id".into(), json!(self.attachment_id));
        map.insert("representation".into(), json!(self.representation));
        if let Some(version) = self.object_version {
            map.insert("object_version".into(), json!(version));
        }
        if let Some(revision) = self.expected_revision {
            map.insert("expected_revision".into(), json!(revision));
        }
        if let Some(offset) = self.offset {
            map.insert("offset".into(), json!(offset));
        }
        if let Some(length) = self.length {
            map.insert("length".into(), json!(length));
        }
        Value::Object(map)
    }
}

/// Explain a `RECEIPT_UNAVAILABLE` refusal that has no reason yet, preserving
/// any existing attachment_read receipt fields.
pub fn explain_attachment_receipt(code: &str, status: StatusCode, details: &mut Value) {
    if code == "RECEIPT_UNAVAILABLE" && details.get("reason").is_none() {
        let fault = match ReceiptFault::from_status(status) {
            ReceiptFault::Busy => ReceiptFault::ReadFailed,
            fault => fault,
        };
        explain_details(details, fault, ReceiptKind::Attachment);
    }
}

/// Enrich an `attachment_read` refusal with `affected_selector` and `next_step`,
/// without altering stored-receipt projection refusals or substituting previews.
pub fn enrich_read_failure(
    code: &str,
    details: &mut Value,
    project: &str,
    selector: &ReadSelector<'_>,
) {
    if details.get("receipt_stored") == Some(&json!(true)) {
        return;
    }
    let Some(next_step) = read_failure_next_step(code, project, selector.attachment_id) else {
        return;
    };
    if !details.is_object() {
        *details = json!({});
    }
    if let Some(fields) = details.as_object_mut() {
        fields.insert("affected_selector".into(), selector.to_value());
        fields.insert("next_step".into(), next_step);
    }
}

pub fn transfer_unavailable_details(
    project: &str,
    selector: &ReadSelector<'_>,
    reason: &str,
) -> Value {
    let attachment_id = selector.attachment_id;
    let next_step = match reason {
        "read_hold_closed" | "read_hold_expiring" => json!({
            "tool": "attachment_read",
            "arguments": {
                "project_id": project,
                "attachment_id": attachment_id,
                "representation": selector.representation,
            },
            "reason": "Read hold is closed or expiring; start a fresh attachment_read without reusing the stale hold.",
        }),
        "ticket_unavailable" => json!({
            "tool": "task_list",
            "arguments": { "project_id": project },
            "reason": "Parent ticket is unavailable; inspect accessible tickets in this project.",
        }),
        "object_removing" => metadata_next_step(
            project,
            attachment_id,
            "Leased object is being removed; inspect attachment metadata and availability without substituting preview bytes.",
        ),
        "object_changed" | "attachment_link_changed" => metadata_next_step(
            project,
            attachment_id,
            "Leased target or object version changed; inspect attachment metadata before requesting bytes again.",
        ),
        _ => metadata_next_step(
            project,
            attachment_id,
            "Leased byte range is no longer valid; inspect attachment metadata for current size and version.",
        ),
    };
    json!({
        "reason": reason,
        "affected_selector": selector.to_value(),
        "next_step": next_step,
    })
}

fn metadata_next_step(project: &str, attachment_id: &str, reason: &str) -> Value {
    json!({
        "tool": "attachment_read",
        "arguments": {
            "project_id": project,
            "attachment_id": attachment_id,
            "representation": "metadata",
        },
        "reason": reason,
    })
}

fn read_failure_next_step(code: &str, project: &str, attachment_id: &str) -> Option<Value> {
    match code {
        "ORIGINAL_CLEANED" => Some(metadata_next_step(
            project,
            attachment_id,
            "Requested original bytes are unavailable; inspect attachment metadata and availability without substituting preview bytes.",
        )),
        "REVISION_CONFLICT" => Some(metadata_next_step(
            project,
            attachment_id,
            "Attachment revision changed; read current attachment metadata before retrying with the updated expected_revision.",
        )),
        "NOT_FOUND" => Some(json!({
            "tool": "attachment_list",
            "arguments": { "project_id": project },
            "reason": "Attachment or object version was not found; list the ticket's attachments with attachment_list (supplying task_id) to locate the current target.",
        })),
        "FORBIDDEN" => Some(json!({
            "tool": "project_list",
            "arguments": {},
            "reason": "Access to this project or attachment read capability was refused; verify active project grants and role permissions.",
        })),
        "UNAUTHENTICATED" => Some(json!({
            "tool": "service_info",
            "arguments": {},
            "reason": "Session credentials are missing, expired, or revoked; re-authenticate and verify active session access.",
        })),
        _ => None,
    }
}
