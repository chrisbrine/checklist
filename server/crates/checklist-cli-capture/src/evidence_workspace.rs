//! Per-attempt evidence workspaces, zero-copy workspace hashing,
//! verified external-reference inspection, and accidental-output warnings.

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod ops;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use ops::*;
mod stream;
pub use stream::*;
#[cfg(test)]
mod tests;

pub use checklist_client::transport::evidence_path::{
    EVIDENCE_ROOT_NAME, EvidenceWorkspacePaths, InspectOutcome, InspectSpec,
    MAX_INSPECT_RANGE_BYTES, WorkspaceHashResult, normalize_relative_path, parse_evidence_selector,
    sanitize_segment,
};
use checklist_client::transport::evidence_path::evidence_paths_overlap;

#[cfg(unix)]
use std::{
    ffi::CString,
    fs::{OpenOptions, Permissions},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    },
};
use std::{
    fs::{self, File, Metadata},
    io,
    path::{Path, PathBuf},
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) struct EvidenceTargetUnavailable<'a> {
    pub task_id: &'a str,
    pub attempt_id: Option<&'a str>,
    pub reason: &'static str,
}

fn refused(code: &'static str) -> io::Error {
    io::Error::other(code)
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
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

fn clean_canonical(path: &Path) -> PathBuf {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    #[cfg(windows)]
    { checklist_client::transport::win32::fs::strip_verbatim(&canon) }
    #[cfg(not(windows))]
    { canon }
}

pub fn prepare_evidence_dirs(
    base_tmp_root: &Path,
    workspace_root: Option<&Path>,
    task_id: &str,
    attempt_id: &str,
) -> io::Result<EvidenceWorkspacePaths> {
    let (task, attempt) = (sanitize_segment(task_id)?, sanitize_segment(attempt_id)?);
    let base_canon = fs::canonicalize(base_tmp_root).map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
    #[cfg(windows)]
    let base_clean = checklist_client::transport::win32::fs::strip_verbatim(&base_canon);
    #[cfg(not(windows))]
    let base_clean = base_canon.clone();
    if workspace_root.is_some_and(|ws| evidence_paths_overlap(&base_clean, &clean_canonical(ws))) {
        return Err(refused("FILE_ACCESS_REQUIRED"));
    }
    create_platform_evidence_dirs(&base_canon, &base_clean, task, attempt)?;
    let root = base_clean.join(EVIDENCE_ROOT_NAME).join(task).join(attempt);
    Ok(EvidenceWorkspacePaths { evidence_dir: root.join("evidence"), scratch_dir: root.join("scratch") })
}

#[cfg(unix)]
fn create_platform_evidence_dirs(
    base_canon: &Path,
    _base_clean: &Path,
    task: &str,
    attempt: &str,
) -> io::Result<()> {
    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    let base_file = OpenOptions::new().read(true).custom_flags(flags).open(base_canon)?;
    let _ = prepare_evidence_dirs_at(&base_file, None, task, attempt)?;
    Ok(())
}

#[cfg(windows)]
fn create_platform_evidence_dirs(
    base_canon: &Path,
    base_clean: &Path,
    task: &str,
    attempt: &str,
) -> io::Result<()> {
    use checklist_client::transport::win32::{dacl, fs as win_fs};
    let _root = win_fs::open_canonical_root(base_canon)?;
    let attempt_dir = dacl::create_private_dir_tree(base_clean, &[EVIDENCE_ROOT_NAME, task, attempt])?;
    dacl::create_private_dir(&attempt_dir.join("scratch"))?;
    dacl::create_private_dir(&attempt_dir.join("evidence"))?;
    Ok(())
}

#[cfg(unix)]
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

#[cfg(unix)]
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

#[cfg(windows)]
fn open_regular_beneath(dir: &File, relative: &str) -> io::Result<(File, Metadata)> {
    checklist_client::transport::win32::fs::open_regular_beneath(dir, relative)
}
