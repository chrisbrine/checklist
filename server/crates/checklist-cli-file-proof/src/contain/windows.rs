//! Windows NTFS reparse-point-safe workspace root pinning and file/folder hashing.

mod dir;

use super::{HashLimits, HashedEntry, PinnedRoot, RelativeTarget, nested_target};
use crate::envelope::EntryKind;
use crate::error::ProofError;
use checklist_cli_host::win32::fs::{self as win_fs, WinFileInfo};
use dir::{hash_directory, hash_handle};
use std::{
    fs::File,
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(super) fn open_root_pin(path: &Path) -> Result<(PathBuf, File, (u64, u64)), ProofError> {
    let descriptor = win_fs::open_canonical_root(path).map_err(|_| ProofError::RootMismatch)?;
    let info = win_fs::file_info(&descriptor).map_err(|_| ProofError::RootMismatch)?;
    if !info.is_dir() {
        return Err(ProofError::RootMismatch);
    }
    Ok((
        win_fs::strip_verbatim(path),
        descriptor,
        (info.volume_serial, info.file_index),
    ))
}

impl PinnedRoot {
    pub(super) fn resolve_relative(
        &self,
        target: &Path,
        kind: EntryKind,
    ) -> Result<RelativeTarget, ProofError> {
        let raw = target.to_str().ok_or(ProofError::OutsideWorkspace)?;
        if raw.is_empty() || raw.contains('\0') {
            return Err(ProofError::OutsideWorkspace);
        }
        let clean = win_fs::strip_verbatim(target);
        let target_str = clean.to_str().ok_or(ProofError::OutsideWorkspace)?;
        let root_str = self.path.to_str().ok_or(ProofError::RootMismatch)?;
        if target_str.eq_ignore_ascii_case(root_str) {
            return self.resolve_root_target(kind);
        }
        let rest = strip_if_absolute(target, raw, target_str, root_str)?;
        parse_windows_nested(rest)
    }

    pub(super) fn hash_dir(
        &self,
        relative: Option<&str>,
        name: String,
        limits: HashLimits,
    ) -> Result<HashedEntry, ProofError> {
        let Some(rel) = relative else {
            return self.hash_dir_at(&self.descriptor, name, limits);
        };
        let (dir, info) = self.open_nested(rel, false)?;
        if !info.is_dir() {
            return Err(ProofError::UnsupportedKind);
        }
        let hashed = self.hash_dir_at(&dir, name, limits)?;
        let (_, after) = self.open_nested(rel, false)?;
        if after != info {
            return Err(ProofError::Changed);
        }
        Ok(hashed)
    }

    pub(super) fn hash_regular(
        &self,
        relative: &str,
        name: String,
        limits: HashLimits,
    ) -> Result<HashedEntry, ProofError> {
        let (file, expected) = self.open_nested(relative, true)?;
        if !expected.is_regular_file() || expected.links != 1 {
            return Err(ProofError::UnsupportedKind);
        }
        let (size, sha256) = hash_handle(&file, &expected, limits.max_file_bytes)?;
        let (_, after) = self.open_nested(relative, false)?;
        if after != expected {
            return Err(ProofError::Changed);
        }
        HashedEntry::build(EntryKind::File, name, size, sha256)
    }

    fn open_nested(
        &self,
        relative: &str,
        read_data: bool,
    ) -> Result<(File, WinFileInfo), ProofError> {
        let root = win_fs::final_path(&self.descriptor).map_err(|_| ProofError::RootMismatch)?;
        open_beneath(root, self.pin.0, relative, read_data)
    }

    fn hash_dir_at(
        &self,
        dir: &File,
        name: String,
        limits: HashLimits,
    ) -> Result<HashedEntry, ProofError> {
        let (size, sha256) = hash_directory(dir, self.pin.0, limits)?;
        HashedEntry::build(EntryKind::Directory, name, size, sha256)
    }
}

fn open_beneath(
    mut current: PathBuf,
    volume: u64,
    relative: &str,
    read_data: bool,
) -> Result<(File, WinFileInfo), ProofError> {
    let parts = win_fs::split_relative(relative).map_err(|_| ProofError::OutsideWorkspace)?;
    for (idx, part) in parts.iter().enumerate() {
        current.push(part);
        let last = idx + 1 == parts.len();
        let handle = win_fs::open_nofollow(&current, last && read_data).map_err(map_open_err)?;
        let info = win_fs::file_info(&handle).map_err(|_| ProofError::UnsupportedKind)?;
        check_step_info(&info, volume, last)?;
        if last {
            return Ok((handle, info));
        }
    }
    Err(ProofError::OutsideWorkspace)
}

fn check_step_info(info: &WinFileInfo, volume: u64, last: bool) -> Result<(), ProofError> {
    if info.volume_serial != volume {
        return Err(ProofError::OutsideWorkspace);
    }
    if info.is_reparse_point() {
        return Err(ProofError::SymlinkEscape);
    }
    if !last && !info.is_dir() {
        return Err(ProofError::OutsideWorkspace);
    }
    Ok(())
}

fn strip_if_absolute<'a>(
    target: &Path,
    raw: &'a str,
    target_str: &'a str,
    root_str: &str,
) -> Result<&'a str, ProofError> {
    if !(target.is_absolute() || raw.starts_with(['/', '\\'])) {
        return Ok(raw);
    }
    let t_low = target_str.replace('\\', "/").to_ascii_lowercase();
    let r_low = root_str.replace('\\', "/").to_ascii_lowercase();
    let r_low = r_low.trim_end_matches('/');
    t_low
        .strip_prefix(r_low)
        .filter(|tail| tail.starts_with('/'))
        .map(|_| &target_str[r_low.len() + 1..])
        .ok_or(ProofError::OutsideWorkspace)
}

fn parse_windows_nested(rest: &str) -> Result<RelativeTarget, ProofError> {
    let norm = rest.replace('\\', "/");
    if norm.ends_with('/') || norm.contains("//") {
        return Err(ProofError::OutsideWorkspace);
    }
    let parts = win_fs::split_relative(&norm).map_err(|_| ProofError::OutsideWorkspace)?;
    nested_target(&parts)
}

pub(super) fn map_open_err(err: std::io::Error) -> ProofError {
    match err.kind() {
        ErrorKind::NotFound => ProofError::Missing,
        _ => ProofError::OutsideWorkspace,
    }
}
