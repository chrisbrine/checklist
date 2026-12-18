//! Path normalization and proposal parsing for `work_reservations_preview` (CL-654).

use checklist_domain::identity::{Digest, identifier_valid};
use checklist_store_projects::{Fault, checkpoint::invalid};
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScopeAccess {
    Read,
    Write,
}

impl ScopeAccess {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

#[derive(Clone)]
pub(crate) struct NormalizedFileScope {
    pub(crate) declared_path: String,
    pub(crate) canonical_path: String,
    pub(crate) access: ScopeAccess,
    pub(crate) storage_id: Option<String>,
}

#[derive(Clone)]
pub(crate) struct LaneProposal {
    pub(crate) lane_id: String,
    pub(crate) units: i64,
}

#[derive(Clone)]
pub(crate) struct ActiveLaneUsage {
    pub(crate) attempt_id: String,
    pub(crate) lane_id: String,
    pub(crate) units: i64,
}

#[derive(Clone)]
pub struct ProposalInput {
    pub task_id: String,
    pub key: Option<String>,
    pub attempt_id: Option<String>,
    pub storage_id: Option<String>,
    pub scope_known: bool,
    pub(crate) file_scopes: Vec<NormalizedFileScope>,
    pub(crate) lane_scopes: Vec<LaneProposal>,
    pub(crate) shared_resources: Vec<String>,
}

impl ProposalInput {
    /// Construct a proposal with unknown scopes for a candidate task.
    pub fn unknown_scope(task_id: String, key: Option<String>) -> Self {
        Self {
            task_id,
            key,
            attempt_id: None,
            storage_id: None,
            scope_known: false,
            file_scopes: Vec::new(),
            lane_scopes: Vec::new(),
            shared_resources: Vec::new(),
        }
    }
}

/// Normalize a workspace-relative or absolute path to canonical POSIX `/...` form.
pub(crate) fn normalize_scope_path(raw: &str) -> Result<String, Fault> {
    if raw.is_empty() || raw.len() > 4096 || raw.contains('\0') || raw.contains('\\') {
        return Err(invalid("file_scopes", "valid POSIX path without NUL or backslash"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for seg in raw.split('/') {
        if seg.is_empty() || seg == "." {
            continue;
        }
        if seg == ".." {
            return Err(invalid("file_scopes", "normalized path must not contain '..'"));
        }
        parts.push(seg);
    }
    if parts.is_empty() {
        Ok("/".to_owned())
    } else {
        Ok(format!("/{}", parts.join("/")))
    }
}

/// SHA-256 digest matching `checklist_store_authority::work::attempts::path_hash`.
pub(crate) fn path_digest(canonical: &str) -> Vec<u8> {
    Digest::hash(canonical.as_bytes()).as_bytes().to_vec()
}

/// All ancestor path digests (including root `/` and `canonical`) for indexed prefix lookup.
pub(crate) fn ancestor_digests(canonical: &str) -> Vec<Vec<u8>> {
    let mut out = BTreeSet::new();
    out.insert(path_digest("/"));
    for (idx, _) in canonical.match_indices('/').skip(1) {
        out.insert(path_digest(&canonical[..idx]));
    }
    out.insert(path_digest(canonical));
    out.into_iter().collect()
}

/// Parse one proposal entry from `work_reservations_preview` or `triage_parallel_suggest`.
pub fn parse_proposal(raw: &Value) -> Result<ProposalInput, Fault> {
    let obj = raw.as_object().ok_or_else(|| invalid("proposals", "proposal object"))?;
    let task_id = obj
        .get("task_id")
        .and_then(Value::as_str)
        .filter(|s| identifier_valid(s))
        .ok_or_else(|| invalid("proposals.task_id", "valid task_id"))?
        .to_owned();
    let attempt_id = optional_id(obj.get("attempt_id"), "proposals.attempt_id")?;
    let storage_id = optional_id(obj.get("storage_id"), "proposals.storage_id")?;
    let explicit_known = obj
        .get("scope_known")
        .map(|v| v.as_bool().ok_or_else(|| invalid("proposals.scope_known", "boolean")))
        .transpose()?;
    let file_scopes = parse_bounded(obj.get("file_scopes"), 200, "file_scopes", parse_file_scope)?;
    let lane_scopes = parse_bounded(obj.get("lane_scopes"), 200, "lane_scopes", parse_lane_scope)?;
    let shared_resources = parse_bounded(obj.get("shared_resources"), 50, "shared_resources", parse_shared_resource)?;
    let scope_known = explicit_known.unwrap_or(!file_scopes.is_empty());
    Ok(ProposalInput {
        task_id, key: None, attempt_id, storage_id, scope_known, file_scopes, lane_scopes, shared_resources,
    })
}

fn parse_bounded<T>(
    raw: Option<&Value>,
    max: usize,
    field: &str,
    parse_one: fn(&Value) -> Result<T, Fault>,
) -> Result<Vec<T>, Fault> {
    let Some(val) = raw.filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = val
        .as_array()
        .filter(|a| a.len() <= max)
        .ok_or_else(|| invalid(field, &format!("array of at most {max} items")))?;
    arr.iter().map(parse_one).collect()
}

fn parse_file_scope(item: &Value) -> Result<NormalizedFileScope, Fault> {
    let obj = item.as_object().ok_or_else(|| invalid("file_scopes", "file scope object"))?;
    let declared = obj
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("file_scopes.path", "non-empty path string"))?;
    let canonical = normalize_scope_path(declared)?;
    let access = match obj.get("access").and_then(Value::as_str) {
        Some("read") => ScopeAccess::Read,
        Some("write") => ScopeAccess::Write,
        _ => return Err(invalid("file_scopes.access", "'read' or 'write'")),
    };
    let storage_id = optional_id(obj.get("storage_id"), "file_scopes.storage_id")?;
    Ok(NormalizedFileScope {
        declared_path: declared.to_owned(),
        canonical_path: canonical,
        access,
        storage_id,
    })
}

fn parse_lane_scope(item: &Value) -> Result<LaneProposal, Fault> {
    let obj = item.as_object().ok_or_else(|| invalid("lane_scopes", "lane object"))?;
    let lane_id = obj
        .get("lane_id")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 100
                && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        })
        .ok_or_else(|| invalid("lane_scopes.lane_id", "valid lane_id"))?;
    let units = obj.get("units").and_then(Value::as_i64).unwrap_or(1);
    if !(1..=32).contains(&units) {
        return Err(invalid("lane_scopes.units", "integer between 1 and 32"));
    }
    Ok(LaneProposal { lane_id: lane_id.to_owned(), units })
}

fn parse_shared_resource(item: &Value) -> Result<String, Fault> {
    let s = item
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 200 && !s.contains('\0'))
        .ok_or_else(|| invalid("shared_resources", "non-empty resource name up to 200 bytes"))?;
    Ok(s.to_ascii_lowercase())
}

fn optional_id(val: Option<&Value>, field: &str) -> Result<Option<String>, Fault> {
    match val {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_str()
            .filter(|s| identifier_valid(s))
            .map(|s| Some(s.to_owned()))
            .ok_or_else(|| invalid(field, "valid identifier")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_paths_and_rejects_parent_traversal() {
        assert_eq!(normalize_scope_path("src//lib.rs/").unwrap(), "/src/lib.rs");
        assert_eq!(normalize_scope_path("./server/src").unwrap(), "/server/src");
        assert_eq!(normalize_scope_path("/").unwrap(), "/");
        assert!(normalize_scope_path("../secret").is_err());
        assert!(normalize_scope_path("src/../../etc").is_err());
        assert!(normalize_scope_path("").is_err());
    }
}
