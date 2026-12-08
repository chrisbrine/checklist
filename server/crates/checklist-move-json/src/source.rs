//! Source statements of a legacy capture: the operator source fence and the owner
//! archive selection (parity row 195), and the 7Aa fingerprint preimage. The exporter
//! and the importer both read them here, so the two sides cannot drift.

use crate::Result;
use serde::Deserialize;
use serde_json::{Value, json};

pub const FENCE_FORMAT: &str = "checklist-source-fence";
pub const SELECTION_FORMAT: &str = "checklist-archive-selection";

/// A checked source statement. `Id` is the caller's UUID type. An owner archive
/// selection names its ID `selection_id`; it is kept here as `fence_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Statement<Id> {
    pub format: String,
    pub version: u32,
    pub fence_id: Id,
    pub source_incarnation: Id,
    pub source_manifest_sha256: String,
    pub captured_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw<Id> {
    format: String,
    version: u32,
    fence_id: Option<Id>,
    selection_id: Option<Id>,
    source_incarnation: Id,
    source_manifest_sha256: String,
    captured_at: String,
}

impl<Id: for<'de> Deserialize<'de>> Statement<Id> {
    /// Parse a version 1 statement of `format`. The ID key must agree with the
    /// format, the IDs must not be nil (`nil`) and the manifest digest must be
    /// lowercase SHA-256 hex.
    pub fn parse(bytes: &[u8], format: &str, nil: fn(&Id) -> bool) -> Result<Self> {
        let raw: Raw<Id> = serde_json::from_slice(bytes).map_err(|_| "source statement JSON")?;
        let fence_id = match (raw.format.as_str(), raw.fence_id, raw.selection_id) {
            (FENCE_FORMAT, Some(id), None) | (SELECTION_FORMAT, None, Some(id)) => id,
            _ => return Err("unsupported source statement"),
        };
        if raw.format != format
            || raw.version != 1
            || nil(&fence_id)
            || nil(&raw.source_incarnation)
            || !is_digest(&raw.source_manifest_sha256)
        {
            return Err("unsupported source statement");
        }
        Ok(Self {
            format: raw.format,
            version: raw.version,
            fence_id,
            source_incarnation: raw.source_incarnation,
            source_manifest_sha256: raw.source_manifest_sha256,
            captured_at: raw.captured_at,
        })
    }

    pub fn is_archive(&self) -> bool {
        self.format == SELECTION_FORMAT
    }
}

/// The 7Aa fingerprint preimage of a capture. An owner archive adds `source_kind`,
/// so a bundle sealed from a selection never matches a fence preimage, and the reverse.
pub fn fingerprint_scope(
    store_id: &str,
    operation_id: &str,
    manifest_sha256: &str,
    sqlite_sha256: &str,
    sqlite_bytes: u64,
    archive: bool,
) -> Value {
    let mut scope = json!({
        "store_id": store_id,
        "capture_operation_id": operation_id,
        "capture_manifest_sha256": manifest_sha256,
        "sqlite_sha256": sqlite_sha256,
        "sqlite_bytes": sqlite_bytes.to_string(),
    });
    if archive {
        scope["source_kind"] = json!("owner_archive");
    }
    scope
}

/// Lowercase SHA-256 hex.
pub fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIL: &str = "00000000-0000-0000-0000-000000000000";

    fn statement(format: &str, id_keys: &[(&str, &str)]) -> Value {
        let mut value = json!({
            "format": format,
            "version": 1,
            "source_incarnation": "22222222-2222-2222-2222-222222222222",
            "source_manifest_sha256": "a".repeat(64),
            "captured_at": "2026-11-29T12:44:37Z",
        });
        for (key, id) in id_keys {
            value[*key] = json!(id);
        }
        value
    }

    fn parse(value: &Value, format: &str) -> Result<Statement<String>> {
        let bytes = serde_json::to_vec(value).unwrap();
        Statement::parse(&bytes, format, |id: &String| id == NIL)
    }

    const ID: &str = "11111111-1111-1111-1111-111111111111";

    #[test]
    fn each_format_accepts_only_its_own_id_key() {
        let fence = parse(&statement(FENCE_FORMAT, &[("fence_id", ID)]), FENCE_FORMAT).unwrap();
        assert_eq!((fence.fence_id.as_str(), fence.is_archive()), (ID, false));
        let selection = statement(SELECTION_FORMAT, &[("selection_id", ID)]);
        let selection = parse(&selection, SELECTION_FORMAT).unwrap();
        assert_eq!(
            (selection.fence_id.as_str(), selection.is_archive()),
            (ID, true)
        );
        for (format, keys) in [
            (FENCE_FORMAT, &[("selection_id", ID)][..]),
            (SELECTION_FORMAT, &[("fence_id", ID)][..]),
            (FENCE_FORMAT, &[("fence_id", ID), ("selection_id", ID)][..]),
            (
                SELECTION_FORMAT,
                &[("fence_id", ID), ("selection_id", ID)][..],
            ),
            (SELECTION_FORMAT, &[][..]),
        ] {
            assert_eq!(
                parse(&statement(format, keys), format),
                Err("unsupported source statement"),
                "{format} {keys:?}"
            );
        }
    }

    #[test]
    fn statement_refuses_nil_ids_other_versions_formats_and_digests() {
        let good = statement(SELECTION_FORMAT, &[("selection_id", ID)]);
        let mut cases = Vec::new();
        for (key, value) in [
            ("selection_id", json!(NIL)),
            ("source_incarnation", json!(NIL)),
            ("version", json!(2)),
            ("source_manifest_sha256", json!("A".repeat(64))),
            ("source_manifest_sha256", json!("a".repeat(63))),
        ] {
            let mut changed = good.clone();
            changed[key] = value;
            cases.push((changed, SELECTION_FORMAT, "unsupported source statement"));
        }
        cases.push((good.clone(), FENCE_FORMAT, "unsupported source statement"));
        let mut unknown = good.clone();
        unknown["extra"] = json!(true);
        cases.push((unknown, SELECTION_FORMAT, "source statement JSON"));
        for (value, format, refusal) in cases {
            assert_eq!(parse(&value, format), Err(refusal), "{value}");
        }
    }
}
