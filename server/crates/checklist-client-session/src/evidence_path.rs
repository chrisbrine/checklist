//! Platform-generic evidence workspace path selectors, overlap checks, and models.

use std::{
    io,
    path::{Path, PathBuf},
};

pub const EVIDENCE_ROOT_NAME: &str = "checklist-evidence";
pub const MAX_INSPECT_RANGE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ID_LEN: usize = 128;
const MAX_REL_LEN: usize = 4096;

pub struct EvidenceWorkspacePaths {
    pub evidence_dir: PathBuf,
    pub scratch_dir: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspaceHashResult {
    pub relative_path: String,
    pub size: u64,
    pub sha256: String,
    pub evidence_class: Option<String>,
}

pub struct InspectSpec<'a> {
    pub relative_path: &'a str,
    pub expected_size: u64,
    pub expected_sha256: &'a str,
    pub offset: u64,
    pub length: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InspectOutcome {
    Verified {
        relative_path: String,
        size: u64,
        sha256: String,
        offset: u64,
        length: u64,
        range_sha256: String,
    },
    Missing {
        relative_path: String,
    },
    Changed {
        relative_path: String,
        expected_size: u64,
        actual_size: u64,
        expected_sha256: String,
        actual_sha256: String,
    },
}

fn refused(code: &'static str) -> io::Error {
    io::Error::other(code)
}

pub fn sanitize_segment(raw: &str) -> io::Result<&str> {
    let ok = !raw.is_empty()
        && raw.len() <= MAX_ID_LEN
        && raw != "."
        && raw != ".."
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    ok.then_some(raw).ok_or_else(|| refused("INVALID_INPUT"))
}

pub fn normalize_relative_path(path: &str) -> io::Result<String> {
    let bad = path.is_empty()
        || path.len() > MAX_REL_LEN
        || path.starts_with('/')
        || path.contains(['\\', ':'])
        || path.chars().any(char::is_control)
        || path
            .split('/')
            .any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"));
    if bad {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(path.to_owned())
}

fn norm_sep(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

fn path_has_prefix(path: &str, prefix: &str) -> bool {
    if prefix.is_empty() {
        return false;
    }
    let (p, pf) = if cfg!(windows) {
        (path.to_ascii_lowercase(), prefix.to_ascii_lowercase())
    } else {
        (path.to_owned(), prefix.to_owned())
    };
    p == pf || p.strip_prefix(&pf).is_some_and(|r| r.starts_with('/'))
}

fn strip_root_prefix<'a>(path: &'a str, root: &str) -> Option<&'a str> {
    if root.is_empty() {
        return None;
    }
    let matched = if cfg!(windows) {
        path.to_ascii_lowercase()
            .strip_prefix(&root.to_ascii_lowercase())
            .is_some_and(|r| r.starts_with('/'))
    } else {
        path.strip_prefix(root).is_some_and(|r| r.starts_with('/'))
    };
    matched.then(|| &path[root.len() + 1..])
}

pub fn parse_evidence_selector(
    evidence_root: &Path,
    scratch_root: &Path,
    path: &str,
) -> io::Result<String> {
    let norm_path = norm_sep(path);
    let sc = norm_sep(scratch_root.to_str().unwrap_or_default());
    let is_scratch = norm_path == "scratch"
        || norm_path.starts_with("scratch/")
        || path_has_prefix(&norm_path, sc.trim_end_matches('/'));
    if is_scratch {
        return Err(refused("SCRATCH_EVIDENCE_REFUSED"));
    }
    let is_abs = path.starts_with('/') || (cfg!(windows) && Path::new(path).is_absolute());
    if is_abs {
        let ev = norm_sep(evidence_root.to_str().unwrap_or_default());
        let rel = strip_root_prefix(&norm_path, ev.trim_end_matches('/'))
            .ok_or_else(|| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?;
        return normalize_relative_path(rel);
    }
    normalize_relative_path(path)
}

pub fn evidence_paths_overlap(base_clean: &Path, workspace_clean: &Path) -> bool {
    let ev_base = base_clean.join(EVIDENCE_ROOT_NAME);
    let b = norm_sep(&base_clean.to_string_lossy());
    let e = norm_sep(&ev_base.to_string_lossy());
    let w = norm_sep(&workspace_clean.to_string_lossy());
    path_has_prefix(&b, &w) || path_has_prefix(&e, &w) || path_has_prefix(&w, &e)
}

pub fn classify_evidence(path: &str, head: &[u8]) -> Option<String> {
    let img = head.starts_with(b"\x89PNG\r\n\x1a\n")
        || head.starts_with(b"\xff\xd8")
        || (head.len() >= 12 && head.starts_with(b"RIFF") && &head[8..12] == b"WEBP");
    if img {
        return Some("image".into());
    }
    let lower = path.to_ascii_lowercase();
    [
        ".txt", ".md", ".log", ".json", ".csv", ".xml", ".yaml", ".yml", ".toml",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
    .then(|| "text_record".into())
}
