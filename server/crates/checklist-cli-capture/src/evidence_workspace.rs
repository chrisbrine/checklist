//! Per-attempt evidence workspaces, zero-copy workspace hashing,
//! verified external-reference inspection, and accidental-output warnings.

#[cfg(target_os = "linux")]
mod ops;
#[cfg(target_os = "linux")]
pub use ops::*;
mod stream;
pub use stream::*;
#[cfg(test)]
mod tests;

use std::{
    ffi::CString,
    fs::{self, File, Metadata, OpenOptions, Permissions},
    io,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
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
    Missing { relative_path: String },
    Changed {
        relative_path: String,
        expected_size: u64,
        actual_size: u64,
        expected_sha256: String,
        actual_sha256: String,
    },
}

pub(crate) struct EvidenceTargetUnavailable<'a> {
    pub task_id: &'a str,
    pub attempt_id: Option<&'a str>,
    pub reason: &'static str,
}

fn refused(code: &'static str) -> io::Error {
    io::Error::other(code)
}

pub fn sanitize_segment(raw: &str) -> io::Result<&str> {
    let ok = !raw.is_empty() && raw.len() <= MAX_ID_LEN && raw != "." && raw != ".."
        && raw.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    ok.then_some(raw).ok_or_else(|| refused("INVALID_INPUT"))
}

fn normalize_relative_path(path: &str) -> io::Result<String> {
    let bad = path.is_empty() || path.len() > MAX_REL_LEN || path.starts_with('/')
        || path.contains(['\\', ':']) || path.chars().any(char::is_control)
        || path.split('/').any(|p| matches!(p, "" | "." | "..") || p.eq_ignore_ascii_case(".git"));
    if bad { return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")); }
    Ok(path.to_owned())
}

pub(crate) fn validate_evidence_target<'a, T>(
    task_id: &'a str,
    attempt_id: Option<&'a str>,
    workspace: &Path,
    evidence_root: &Path,
    init: impl FnOnce(&'a str, &'a str) -> io::Result<T>,
) -> Result<(&'a str, &'a str, T), EvidenceTargetUnavailable<'a>> {
    let fail = |t: &'a str, a: Option<&'a str>, reason: &'static str| {
        Err(EvidenceTargetUnavailable { task_id: t, attempt_id: a, reason })
    };
    let Ok(task) = sanitize_segment(task_id) else {
        return fail(task_id, attempt_id, "Invalid task_id for host evidence directory.");
    };
    let Some(aid) = attempt_id.and_then(|id| sanitize_segment(id).ok()) else {
        return fail(task, attempt_id, "Claim the ticket first to create an attempt-specific evidence_dir; use attachment_add source.kind=\"report_text\" for UTF-8 reports up to 65,536 bytes.");
    };
    if workspace.starts_with(evidence_root) || evidence_root.starts_with(workspace) {
        return fail(task, Some(aid), "Host evidence directory overlaps the tracked workspace.");
    }
    let Ok(out) = init(task, aid) else {
        return fail(task, Some(aid), "Could not prepare private attempt evidence directory on this host; use attachment_add source.kind=\"report_text\" for UTF-8 reports up to 65,536 bytes.");
    };
    Ok((task, aid, out))
}

pub fn parse_evidence_selector(evidence_root: &Path, scratch_root: &Path, path: &str) -> io::Result<String> {
    let sc = scratch_root.to_str().unwrap_or_default().trim_end_matches('/');
    let is_scratch = path == "scratch" || path.starts_with("scratch/")
        || (!sc.is_empty() && (path == sc || path.strip_prefix(sc).is_some_and(|r| r.starts_with('/'))));
    if is_scratch { return Err(refused("SCRATCH_EVIDENCE_REFUSED")); }
    if path.starts_with('/') {
        let ev = evidence_root.to_str().unwrap_or_default().trim_end_matches('/');
        let rel = path.strip_prefix(ev).and_then(|r| r.strip_prefix('/'))
            .ok_or_else(|| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?;
        return normalize_relative_path(rel);
    }
    normalize_relative_path(path)
}

pub fn prepare_evidence_dirs(
    base_tmp_root: &Path,
    workspace_root: Option<&Path>,
    task_id: &str,
    attempt_id: &str,
) -> io::Result<EvidenceWorkspacePaths> {
    let (task, attempt) = (sanitize_segment(task_id)?, sanitize_segment(attempt_id)?);
    let base_canon = fs::canonicalize(base_tmp_root).map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
    if let Some(ws) = workspace_root {
        let ws_canon = fs::canonicalize(ws).unwrap_or_else(|_| ws.to_path_buf());
        let ev_base = base_canon.join(EVIDENCE_ROOT_NAME);
        if base_canon.starts_with(&ws_canon) || ev_base.starts_with(&ws_canon) || ws_canon.starts_with(&ev_base) {
            return Err(refused("FILE_ACCESS_REQUIRED"));
        }
    }
    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let base_file = OpenOptions::new().read(true).custom_flags(flags).open(&base_canon)?;
    let _ = prepare_evidence_dirs_at(&base_file, None, task, attempt)?;
    let root = base_canon.join(EVIDENCE_ROOT_NAME).join(task).join(attempt);
    Ok(EvidenceWorkspacePaths { evidence_dir: root.join("evidence"), scratch_dir: root.join("scratch") })
}

fn prepare_evidence_dirs_at(
    base: &File,
    owner: Option<(u32, u32)>,
    task_id: &str,
    attempt_id: &str,
) -> io::Result<File> {
    let (task, attempt) = (sanitize_segment(task_id)?, sanitize_segment(attempt_id)?);
    let root = open_private_dir_at(base, EVIDENCE_ROOT_NAME, owner)?;
    let task_dir = open_private_dir_at(&root, task, owner)?;
    let attempt_dir = open_private_dir_at(&task_dir, attempt, owner)?;
    let _scratch = open_private_dir_at(&attempt_dir, "scratch", owner)?;
    open_private_dir_at(&attempt_dir, "evidence", owner)
}

fn open_private_dir_at(parent: &File, name: &str, owner: Option<(u32, u32)>) -> io::Result<File> {
    let c_name = CString::new(name).map_err(|_| refused("INVALID_INPUT"))?;
    // SAFETY: `parent` is a live directory FD and `c_name` is a single NUL-terminated component.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), c_name.as_ptr(), 0o700) } != 0 {
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::AlreadyExists { return Err(err); }
    }
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `parent` is a live directory FD and `c_name` is NUL-terminated.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), c_name.as_ptr(), flags) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: `openat` returned a fresh owned descriptor.
    let dir = unsafe { File::from_raw_fd(fd) };
    let meta = dir.metadata()?;
    if !meta.file_type().is_dir() || owner.is_some_and(|u| (meta.uid(), meta.gid()) != u) {
        return Err(refused("FILE_ACCESS_REQUIRED"));
    }
    dir.set_permissions(Permissions::from_mode(0o700))?;
    Ok(dir)
}

#[cfg(target_os = "linux")]
fn open_regular_beneath(dir: &File, relative: &str) -> io::Result<(File, Metadata)> {
    use std::os::fd::AsFd;
    if !dir.metadata()?.is_dir() { return Err(refused("FILE_ACCESS_REQUIRED")); }
    let resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    let pinned = crate::file_scopes::open_at(dir.as_fd(), relative, libc::O_PATH | libc::O_NOFOLLOW, resolve)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP | libc::EXDEV) => refused("SOURCE_PATH_OUTSIDE_SCOPE"),
            _ => e,
        })?;
    let pinned = File::from(pinned);
    let expected = pinned.metadata()?;
    if expected.file_type().is_symlink() { return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")); }
    if !expected.file_type().is_file() || expected.nlink() != 1 { return Err(refused("FILE_ACCESS_REQUIRED")); }
    let source = OpenOptions::new().read(true)
        .custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK)
        .open(format!("/proc/self/fd/{}", pinned.as_raw_fd()))?;
    Ok((source, expected))
}

#[cfg(target_os = "macos")]
fn open_regular_beneath(dir: &File, relative: &str) -> io::Result<(File, Metadata)> {
    let root_meta = dir.metadata()?;
    if !root_meta.is_dir() { return Err(refused("FILE_ACCESS_REQUIRED")); }
    let c_rel = CString::new(relative).map_err(|_| refused("SOURCE_PATH_OUTSIDE_SCOPE"))?;
    let flags = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW_ANY | libc::O_CLOEXEC;
    // SAFETY: `dir` is a live directory FD and `c_rel` is a NUL-terminated relative path.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), c_rel.as_ptr(), flags) };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return Err(if err.raw_os_error() == Some(libc::ELOOP) { refused("SOURCE_PATH_OUTSIDE_SCOPE") } else { err });
    }
    // SAFETY: `openat` returned a fresh owned descriptor.
    let source = unsafe { File::from_raw_fd(fd) };
    let expected = source.metadata()?;
    if expected.dev() != root_meta.dev() { return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")); }
    if !expected.file_type().is_file() || expected.nlink() != 1 { return Err(refused("FILE_ACCESS_REQUIRED")); }
    Ok((source, expected))
}
