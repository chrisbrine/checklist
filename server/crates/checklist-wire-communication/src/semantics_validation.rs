//! Pure input validation for structured note semantics (`purpose`,
//! `action_requested`, `evidence_refs`) (CL-647).

use crate::message_semantics::MessagePurpose;
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_ACTION_REQUESTED_BYTES: usize = 2000;
const MAX_EVIDENCE_REFS: usize = 20;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceRef {
    pub kind: String,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub sha256: Option<String>,
}

pub fn parse_purpose(raw: Option<&str>) -> Result<Option<MessagePurpose>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    MessagePurpose::from_wire(raw).map(Some).ok_or("purpose")
}

pub fn parse_action(raw: Option<&str>) -> Result<Option<&str>, &'static str> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.len() > MAX_ACTION_REQUESTED_BYTES || raw.contains('\0') {
        return Err("action_requested");
    }
    Ok(Some(trimmed))
}

pub fn validate_evidence_refs(refs: &[EvidenceRef]) -> Result<Vec<Value>, &'static str> {
    if refs.len() > MAX_EVIDENCE_REFS {
        return Err("evidence_refs");
    }
    refs.iter().map(validate_evidence_ref).collect()
}

fn validate_evidence_ref(entry: &EvidenceRef) -> Result<Value, &'static str> {
    let kind = clean_ref_str(&entry.kind, 64, "evidence_refs")?;
    let mut obj = json!({"kind": kind});
    if let Some(ref_id) = entry.id.as_deref() {
        obj["id"] = json!(clean_ref_str(ref_id, 512, "evidence_refs")?);
    }
    if let Some(name) = entry.name.as_deref() {
        obj["name"] = json!(clean_ref_str(name, 256, "evidence_refs")?);
    }
    if let Some(sha) = entry.sha256.as_deref() {
        obj["sha256"] = json!(clean_sha256(sha)?);
    }
    Ok(obj)
}

fn clean_sha256(sha: &str) -> Result<String, &'static str> {
    if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("evidence_refs");
    }
    Ok(sha.to_ascii_lowercase())
}

fn clean_ref_str<'a>(
    raw: &'a str,
    max: usize,
    field: &'static str,
) -> Result<&'a str, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || raw.len() > max || raw.contains('\0') {
        return Err(field);
    }
    Ok(trimmed)
}
