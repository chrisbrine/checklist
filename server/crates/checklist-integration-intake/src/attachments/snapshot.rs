//! Unified `external-snapshot.json` serialization (<= 16 MiB) and compact inline snapshot
//! summary (<= 8 KiB) for PG-only environments (§4.3, `CL-748`, `CL-750`, `CL-755`).

use std::collections::BTreeMap;

use checklist_integration_core::{ExternalItem, SNAPSHOT_MAX_BYTES, truncate_utf8_bytes};
use serde_json::{Map, Value, json};
use time::format_description::well_known::Rfc3339;

use crate::error::IntakeError;
use crate::types::SkippedAttachment;

/// Managed attachment filename reserved for full raw external payloads (§4.3).
pub const SNAPSHOT_FILENAME: &str = "external-snapshot.json";
const INLINE_SUMMARY_MAX_BYTES: usize = 8_192;
const INLINE_MAX_LABELS: usize = 64;
const INLINE_MAX_COMMENT_IDS: usize = 128;
const INLINE_EXCERPT_MAX_BYTES: usize = 2_048;

/// Build `external-snapshot.json` bounded to `SNAPSHOT_MAX_BYTES` (16 MiB UTF-8 JSON, §4.3).
/// Includes structured top-level fields (`labels`, `comments`, `updated_at`, `title`, `state`,
/// `state_label`, `counts`, `external_url`) alongside `raw_payloads` and `skipped_attachments`.
pub fn build_snapshot_json(
    item: &ExternalItem,
    skipped_attachments: &[SkippedAttachment],
) -> Result<Vec<u8>, IntakeError> {
    let mut raw = item.raw_payloads.clone();
    let mut omitted = Vec::new();
    loop {
        let doc = snapshot_document(item, &raw, skipped_attachments, &omitted);
        let bytes = serde_json::to_vec(&doc)
            .map_err(|err| IntakeError::invalid(format!("snapshot encode failed: {err}")))?;
        if (bytes.len() as u64) <= SNAPSHOT_MAX_BYTES {
            return Ok(bytes);
        }
        let Some(largest_key) = find_largest_payload_key(&raw) else {
            return Err(IntakeError::invalid(
                "external-snapshot.json metadata exceeds 16 MiB cap",
            ));
        };
        raw.remove(&largest_key);
        omitted.push(largest_key);
    }
}

/// Build a compact (<= 8 KiB) inline summary `{labels, comment_ids, updated_at, excerpt}`
/// persisted inside `attachments.details` so PG-only readers without Garage S3 can inspect
/// baseline snapshot metadata cleanly.
pub fn build_inline_snapshot_summary(item: &ExternalItem) -> Value {
    let labels: Vec<&str> = item
        .labels
        .iter()
        .take(INLINE_MAX_LABELS)
        .map(String::as_str)
        .collect();
    let comment_ids: Vec<&str> = item
        .comments
        .iter()
        .take(INLINE_MAX_COMMENT_IDS)
        .map(|c| c.external_comment_id.as_str())
        .collect();
    let updated_at = item.updated_at.format(&Rfc3339).unwrap_or_default();
    let mut excerpt_cap = INLINE_EXCERPT_MAX_BYTES;
    loop {
        let excerpt = truncate_utf8_bytes(item.body_markdown.trim(), excerpt_cap);
        let summary = json!({
            "labels": labels,
            "comment_ids": comment_ids,
            "updated_at": updated_at,
            "excerpt": excerpt,
        });
        let fits =
            serde_json::to_vec(&summary).is_ok_and(|bytes| bytes.len() <= INLINE_SUMMARY_MAX_BYTES);
        if fits || excerpt_cap == 0 {
            return summary;
        }
        excerpt_cap /= 2;
    }
}

fn snapshot_document(
    item: &ExternalItem,
    raw_payloads: &BTreeMap<String, Value>,
    skipped_attachments: &[SkippedAttachment],
    omitted_payload_keys: &[String],
) -> Value {
    let mut obj = Map::new();
    obj.insert("schema_version".into(), json!(1));
    obj.insert("provider_id".into(), json!(item.provider_id));
    obj.insert("host".into(), json!(item.host));
    obj.insert("external_scope".into(), json!(item.external_scope));
    obj.insert("external_id".into(), json!(item.external_id));
    obj.insert("external_key".into(), json!(item.external_key));
    obj.insert("short_ref".into(), json!(item.short_ref));
    obj.insert("url".into(), json!(item.url));
    obj.insert("external_url".into(), json!(item.url));
    obj.insert("title".into(), json!(item.title));
    obj.insert("state".into(), json!(item.normalized_state));
    obj.insert("state_label".into(), json!(item.state_label));
    obj.insert(
        "updated_at".into(),
        json!(item.updated_at.format(&Rfc3339).unwrap_or_default()),
    );
    obj.insert(
        "observed_at".into(),
        json!(item.observed_at.format(&Rfc3339).unwrap_or_default()),
    );
    obj.insert("labels".into(), json!(item.labels));
    obj.insert("comments".into(), json!(item.comments));
    obj.insert("counts".into(), json!(item.counts));
    obj.insert("raw_payloads".into(), json!(raw_payloads));
    obj.insert("skipped_attachments".into(), json!(skipped_attachments));
    if !omitted_payload_keys.is_empty() {
        obj.insert("truncated".into(), json!(true));
        obj.insert("omitted_payload_keys".into(), json!(omitted_payload_keys));
    }
    Value::Object(obj)
}

fn find_largest_payload_key(raw: &BTreeMap<String, Value>) -> Option<String> {
    raw.iter()
        .max_by_key(|(_, val)| serde_json::to_vec(val).map_or(0, |b| b.len()))
        .map(|(k, _)| k.clone())
}
