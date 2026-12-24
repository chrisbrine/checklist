//! Pure path normalization, host-path redaction, and overlap classification (`work_impact_preview`).

mod signals;
pub(crate) use signals::{PathSignals, TextMatch, build_signals};

use checklist_domain::authority::contains;
use checklist_domain::identity::Digest;
use checklist_store_projects::ReadError;
use serde_json::json;
use std::collections::BTreeSet;

const MAX_PATH_BYTES: usize = 1024;
const HOST_PREFIXES: &str = "/srv/ /users/ /home/ /var/ /tmp/ /private/ /volumes/ /mnt/ /opt/ \
/etc/ /proc/ /sys/ /root/ /usr/ /workspaces/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProposedPath {
    pub(crate) relative: String,
    pub(crate) canonical: String,
    pub(crate) raw_canonical: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OverlapRelation {
    Exact,
    Ancestor,
    Descendant,
}

impl OverlapRelation {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Exact => "exact",
            Self::Ancestor => "ancestor",
            Self::Descendant => "descendant",
        }
    }
}

pub(crate) fn normalize_proposed_path(raw: &str) -> Result<ProposedPath, ReadError> {
    let trimmed = raw.trim();
    let bad = trimmed.is_empty()
        || trimmed.len() > MAX_PATH_BYTES
        || trimmed.contains(['\0', '\\', ':'])
        || trimmed.chars().any(char::is_control);
    if bad {
        return Err(invalid_path("valid POSIX path up to 1024 bytes"));
    }
    let parts = split_clean_segments(trimmed)?;
    if parts.is_empty() {
        return Err(invalid_path("path with at least one non-root segment"));
    }
    let (rel_parts, stripped) = strip_workspace_segments(&parts);
    let relative = rel_parts.join("/");
    let canonical = format!("/{relative}");
    let raw_canonical = stripped.then(|| format!("/{}", parts.join("/")));
    Ok(ProposedPath {
        relative,
        canonical,
        raw_canonical,
    })
}

fn split_clean_segments(path: &str) -> Result<Vec<&str>, ReadError> {
    let mut parts = Vec::new();
    for seg in path.split('/') {
        if seg == ".." {
            return Err(invalid_path("normalized path without '..' traversal"));
        }
        if !seg.is_empty() && seg != "." {
            parts.push(seg);
        }
    }
    Ok(parts)
}

fn invalid_path(expected: &str) -> ReadError {
    ReadError::Rule(
        "INVALID_INPUT",
        json!({"field": "paths", "expected": expected}),
    )
}

pub(crate) fn overlap_relation(proposed: &str, other: &str) -> Option<OverlapRelation> {
    if proposed == other {
        Some(OverlapRelation::Exact)
    } else if contains(other, proposed) {
        Some(OverlapRelation::Ancestor)
    } else if contains(proposed, other) {
        Some(OverlapRelation::Descendant)
    } else {
        None
    }
}

/// Convert a stored scope path into a safe project-relative path, stripping known workspace roots
/// and returning `None` if a host physical path cannot be safely stripped.
pub(crate) fn sanitize_stored_path(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.contains(['\0', '\\']) || s.chars().any(char::is_control) {
        return None;
    }
    let parts = split_clean_segments(s).ok()?;
    let (rel_parts, stripped) = strip_workspace_segments(&parts);
    if !stripped {
        let lower = s.to_ascii_lowercase();
        if HOST_PREFIXES
            .split_ascii_whitespace()
            .any(|p| lower.starts_with(p))
        {
            return None;
        }
    }
    (!rel_parts.is_empty()).then(|| rel_parts.join("/"))
}

fn strip_workspace_segments<'a>(parts: &'a [&'a str]) -> (&'a [&'a str], bool) {
    if parts.len() > 4 && parts[0] == "srv" && parts[1] == "ai" && parts[2] == "workspaces" {
        (&parts[4..], true)
    } else if parts.len() > 2 && parts[0] == "workspaces" {
        (&parts[2..], true)
    } else {
        (parts, false)
    }
}

/// Match a proposed path against a stored reservation path without leaking host prefixes.
pub(crate) fn match_stored_path(
    proposed: &ProposedPath,
    stored_canonical: &str,
    stored_declared: &str,
) -> Option<(OverlapRelation, String)> {
    if let Some(rel) =
        sanitize_stored_path(stored_canonical).or_else(|| sanitize_stored_path(stored_declared))
    {
        return overlap_relation(&proposed.canonical, &format!("/{rel}")).map(|r| (r, rel));
    }
    match_host_prefixed(proposed, stored_canonical)
        .or_else(|| match_host_prefixed(proposed, stored_declared))
}

fn match_host_prefixed(proposed: &ProposedPath, stored: &str) -> Option<(OverlapRelation, String)> {
    if !stored.starts_with('/') {
        return None;
    }
    if stored.ends_with(&proposed.canonical) {
        return Some((OverlapRelation::Exact, proposed.relative.clone()));
    }
    if let Some(pos) = stored.find(&format!("{}/", proposed.canonical)) {
        let tail = &stored[(pos + 1)..];
        if !tail.is_empty() && !tail.contains("..") {
            return Some((OverlapRelation::Descendant, tail.to_owned()));
        }
    }
    let segs: Vec<&str> = proposed.relative.split('/').collect();
    for len in (2..segs.len()).rev() {
        let cand = segs[..len].join("/");
        if stored.ends_with(&format!("/{cand}")) {
            return Some((OverlapRelation::Ancestor, cand));
        }
    }
    None
}

pub(crate) fn path_digest(canonical: &str) -> Vec<u8> {
    Digest::hash(canonical.as_bytes()).as_bytes().to_vec()
}

pub(crate) fn ancestor_digests(canonical: &str) -> Vec<Vec<u8>> {
    let mut out = BTreeSet::from([path_digest("/"), path_digest(canonical)]);
    for (idx, _) in canonical.match_indices('/').skip(1) {
        out.insert(path_digest(&canonical[..idx]));
    }
    out.into_iter().collect()
}

pub(crate) fn extract_crate_name(relative: &str) -> Option<String> {
    let parts: Vec<&str> = relative.split('/').collect();
    parts
        .windows(2)
        .find_map(|w| (w[0] == "crates" && !w[1].is_empty()).then(|| w[1].to_owned()))
}

pub(crate) fn batch_scope_paths(scope: &serde_json::Value) -> (&str, &str) {
    let path = scope["path"].as_str();
    let canon = scope["canonical_key"]
        .as_str()
        .or_else(|| scope["canonical_path"].as_str())
        .or(path)
        .unwrap_or("");
    let decl = scope["declared_path"].as_str().or(path).unwrap_or(canon);
    (canon, decl)
}
