//! Snapshot JSON parsing supporting `ExternalSnapshotDocument`, bare `ExternalItem`,
//! structured intake snapshots (`labels`/`comments`/`updated_at`), compact
//! `PriorExternalSnapshot` summaries, and `raw_payloads`-only intake snapshots (§4.3, §6.3).

use std::collections::BTreeSet;

use checklist_integration_core::{ExternalItem, ExternalItemCounts, NormalizedExternalState};
use serde_json::Value;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::error::ActivityError;
use crate::model::PriorExternalSnapshot;
use crate::snapshot::ExternalSnapshotDocument;

/// Parse a `PriorExternalSnapshot` from stored `external-snapshot.json` bytes or a compact
/// inline summary JSON payload.
pub fn parse_prior_snapshot(bytes: &[u8]) -> Result<PriorExternalSnapshot, ActivityError> {
    let raw: Value = serde_json::from_slice(bytes)
        .map_err(|err| ActivityError::Serialization(format!("invalid snapshot JSON: {err}")))?;
    if let Ok(doc) = serde_json::from_slice::<ExternalSnapshotDocument>(bytes) {
        return Ok(snapshot_from_item(&doc.item));
    }
    if let Ok(item) = serde_json::from_slice::<ExternalItem>(bytes) {
        return Ok(snapshot_from_item(&item));
    }
    if let Ok(direct) = serde_json::from_slice::<PriorExternalSnapshot>(bytes) {
        return Ok(direct);
    }
    Ok(extract_structured_or_raw_snapshot(&raw))
}

fn snapshot_from_item(item: &ExternalItem) -> PriorExternalSnapshot {
    let comment_ids: BTreeSet<String> = item
        .comments
        .iter()
        .map(|c| c.external_comment_id.clone())
        .collect();
    PriorExternalSnapshot {
        labels: item.labels.clone(),
        comment_ids,
        updated_at: Some(item.updated_at),
        normalized_state: Some(item.normalized_state),
        state_label: Some(item.state_label.clone()),
        counts: item.counts.clone(),
    }
}

fn extract_structured_or_raw_snapshot(raw: &Value) -> PriorExternalSnapshot {
    let root = raw.get("item").unwrap_or(raw);
    let labels = extract_labels(root, raw);
    let comment_ids = extract_comment_ids(root, raw);
    let updated_at = extract_updated_at(root, raw);
    let normalized_state = root
        .get("normalized_state")
        .and_then(|v| serde_json::from_value::<NormalizedExternalState>(v.clone()).ok());
    let state_label = root
        .get("state_label")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let counts = root
        .get("counts")
        .and_then(|v| serde_json::from_value::<ExternalItemCounts>(v.clone()).ok());
    PriorExternalSnapshot {
        labels,
        comment_ids,
        updated_at,
        normalized_state,
        state_label,
        counts,
    }
}

fn extract_labels(root: &Value, raw: &Value) -> Vec<String> {
    if let Some(arr) = root.get("labels").and_then(Value::as_array) {
        return collect_label_values(arr);
    }
    raw.get("raw_payloads")
        .and_then(|rp| rp.get("issue"))
        .and_then(|iss| iss.get("labels"))
        .and_then(Value::as_array)
        .map(|arr| collect_label_values(arr))
        .unwrap_or_default()
}

fn collect_label_values(arr: &[Value]) -> Vec<String> {
    arr.iter()
        .filter_map(|entry| {
            entry
                .as_str()
                .or_else(|| entry.get("name").and_then(Value::as_str))
        })
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

fn extract_comment_ids(root: &Value, raw: &Value) -> BTreeSet<String> {
    if let Some(arr) = root.get("comment_ids").and_then(Value::as_array) {
        return collect_id_strings(arr);
    }
    if let Some(arr) = root.get("comments").and_then(Value::as_array) {
        return collect_comment_object_ids(arr);
    }
    let Some(raw_payloads) = raw.get("raw_payloads") else {
        return BTreeSet::new();
    };
    raw_payloads
        .get("comments")
        .or_else(|| raw_payloads.get("notes"))
        .and_then(Value::as_array)
        .map(|arr| collect_comment_object_ids(arr))
        .unwrap_or_default()
}

fn collect_id_strings(arr: &[Value]) -> BTreeSet<String> {
    arr.iter().filter_map(value_as_id_string).collect()
}

fn collect_comment_object_ids(arr: &[Value]) -> BTreeSet<String> {
    arr.iter()
        .filter_map(|entry| {
            entry
                .get("external_comment_id")
                .or_else(|| entry.get("id"))
                .and_then(value_as_id_string)
        })
        .collect()
}

fn value_as_id_string(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(s.to_owned());
    }
    if let Some(n) = val.as_u64() {
        return Some(n.to_string());
    }
    val.as_i64().map(|n| n.to_string())
}

fn extract_updated_at(root: &Value, raw: &Value) -> Option<OffsetDateTime> {
    let candidate = root.get("updated_at").and_then(Value::as_str).or_else(|| {
        let issue = raw.get("raw_payloads").and_then(|rp| rp.get("issue"))?;
        issue
            .get("updated_at")
            .or_else(|| issue.get("lastSeen"))
            .and_then(Value::as_str)
    })?;
    OffsetDateTime::parse(candidate, &Rfc3339).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_structured_intake_snapshot_with_top_level_fields() {
        let doc = json!({
            "schema_version": 1,
            "provider_id": "github",
            "host": "github.com",
            "external_scope": "acme/app",
            "external_id": "42",
            "labels": ["bug", "priority:high"],
            "comments": [
                {"external_comment_id": "c-10", "body_markdown": "first"},
                {"external_comment_id": "c-11", "body_markdown": "second"}
            ],
            "updated_at": "2026-12-26T10:15:00Z",
            "raw_payloads": {
                "issue": {"labels": [{"name": "stale-raw-label"}]},
                "comments": [{"id": 999}]
            }
        });
        let parsed = parse_prior_snapshot(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert_eq!(parsed.labels, vec!["bug", "priority:high"]);
        assert_eq!(
            parsed.comment_ids,
            BTreeSet::from(["c-10".to_owned(), "c-11".to_owned()])
        );
        assert_eq!(
            parsed.updated_at,
            Some(OffsetDateTime::parse("2026-12-26T10:15:00Z", &Rfc3339).unwrap())
        );
    }

    #[test]
    fn parses_raw_payloads_only_github_and_gitea_intake_snapshot() {
        let doc = json!({
            "schema_version": 1,
            "provider_id": "github",
            "host": "github.com",
            "external_scope": "acme/app",
            "external_id": "42",
            "observed_at": "2026-12-26T10:20:00Z",
            "raw_payloads": {
                "issue": {
                    "updated_at": "2026-12-26T10:12:30Z",
                    "labels": [{"name": "bug"}, {"name": "triage"}]
                },
                "comments": [{"id": 1001}, {"id": "1002"}]
            },
            "skipped_attachments": []
        });
        let parsed = parse_prior_snapshot(&serde_json::to_vec(&doc).unwrap()).unwrap();
        assert_eq!(parsed.labels, vec!["bug", "triage"]);
        assert_eq!(
            parsed.comment_ids,
            BTreeSet::from(["1001".to_owned(), "1002".to_owned()])
        );
        assert_eq!(
            parsed.updated_at,
            Some(OffsetDateTime::parse("2026-12-26T10:12:30Z", &Rfc3339).unwrap())
        );
    }

    #[test]
    fn parses_raw_payloads_only_sentry_snapshot_and_inline_summary() {
        let sentry_doc = json!({
            "schema_version": 1,
            "provider_id": "sentry",
            "raw_payloads": {
                "issue": {"lastSeen": "2026-12-26T11:00:00Z"},
                "comments": [{"id": "note-77"}]
            }
        });
        let parsed = parse_prior_snapshot(&serde_json::to_vec(&sentry_doc).unwrap()).unwrap();
        assert!(parsed.labels.is_empty());
        assert_eq!(parsed.comment_ids, BTreeSet::from(["note-77".to_owned()]));
        assert_eq!(
            parsed.updated_at,
            Some(OffsetDateTime::parse("2026-12-26T11:00:00Z", &Rfc3339).unwrap())
        );

        let inline = serde_json::to_vec(&parsed).unwrap();
        assert_eq!(parse_prior_snapshot(&inline).unwrap(), parsed);
    }
}
