//! Unix `openat`/`O_NOFOLLOW`-based workspace root pinning and file/folder hashing.

use super::{
    HashLimits, HashedEntry, PinnedRoot, RelativeTarget, dir, hash_stream, nested_target,
    open::{
        Observation, open_beneath, open_canonical_root, open_self_dir, parse_raw_segments,
        pin_leaf, read_metadata, to_cstring,
    },
};
use crate::envelope::EntryKind;
use crate::error::ProofError;
use checklist_domain::identity::Digest;
use std::{
    fs::File,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

pub(super) fn open_root_pin(path: &Path) -> Result<(PathBuf, File, (u64, u64)), ProofError> {
    let descriptor = open_canonical_root(path)?;
    let info = read_metadata(&descriptor).map_err(|_| ProofError::RootMismatch)?;
    if info.file_type() != libc::S_IFDIR {
        return Err(ProofError::RootMismatch);
    }
    Ok((path.to_path_buf(), descriptor, (info.device, info.inode)))
}

impl PinnedRoot {
    pub(super) fn resolve_relative(
        &self,
        target: &Path,
        kind: EntryKind,
    ) -> Result<RelativeTarget, ProofError> {
        let raw = target.as_os_str().as_bytes();
        if raw.is_empty() || raw.contains(&0) {
            return Err(ProofError::OutsideWorkspace);
        }
        if target.as_os_str() == self.path.as_os_str() {
            return self.resolve_root_target(kind);
        }
        let rest = if raw.starts_with(b"/") {
            raw.strip_prefix(self.path.as_os_str().as_bytes())
                .and_then(|tail| tail.strip_prefix(b"/"))
                .ok_or(ProofError::OutsideWorkspace)?
        } else {
            raw
        };
        let parts = parse_raw_segments(rest)?;
        nested_target(&parts)
    }

    pub(super) fn hash_regular(
        &self,
        relative: &str,
        name: String,
        limits: HashLimits,
    ) -> Result<HashedEntry, ProofError> {
        let (crel, expected) = self.pin_expected_entry(relative, libc::S_IFREG)?;
        if expected.links != 1 {
            return Err(ProofError::UnsupportedKind);
        }
        let file = open_beneath(&self.descriptor, &crel, libc::O_RDONLY | libc::O_NONBLOCK)?;
        let (size, sha256) = hash_fd(&file, &expected, limits.max_file_bytes)?;
        if read_metadata(&pin_leaf(&self.descriptor, &crel)?)? != expected {
            return Err(ProofError::Changed);
        }
        HashedEntry::build(EntryKind::File, name, size, sha256)
    }

    pub(super) fn hash_dir(
        &self,
        relative: Option<&str>,
        name: String,
        limits: HashLimits,
    ) -> Result<HashedEntry, ProofError> {
        match relative {
            None => {
                let dir = open_self_dir(&self.descriptor, self.pin)?;
                let (size, sha256) = dir::hash_directory(&dir, self.pin.0, limits)?;
                HashedEntry::build(EntryKind::Directory, name, size, sha256)
            }
            Some(rel) => self.hash_nested_dir(rel, name, limits),
        }
    }

    fn hash_nested_dir(
        &self,
        relative: &str,
        name: String,
        limits: HashLimits,
    ) -> Result<HashedEntry, ProofError> {
        let (crel, expected) = self.pin_expected_entry(relative, libc::S_IFDIR)?;
        let dir = open_beneath(
            &self.descriptor,
            &crel,
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK,
        )?;
        if read_metadata(&dir)? != expected {
            return Err(ProofError::Changed);
        }
        let (size, sha256) = dir::hash_directory(&dir, self.pin.0, limits)?;
        if read_metadata(&dir)? != expected
            || read_metadata(&pin_leaf(&self.descriptor, &crel)?)? != expected
        {
            return Err(ProofError::Changed);
        }
        HashedEntry::build(EntryKind::Directory, name, size, sha256)
    }

    fn pin_expected_entry(
        &self,
        relative: &str,
        expected_type: libc::mode_t,
    ) -> Result<(std::ffi::CString, Observation), ProofError> {
        let crel = to_cstring(relative.as_ref())?;
        let pin = pin_leaf(&self.descriptor, &crel)?;
        let expected = read_metadata(&pin)?;
        if expected.file_type() == libc::S_IFLNK {
            return Err(ProofError::SymlinkEscape);
        }
        if expected.file_type() != expected_type {
            return Err(ProofError::UnsupportedKind);
        }
        if expected.device != self.pin.0 {
            return Err(ProofError::OutsideWorkspace);
        }
        Ok((crel, expected))
    }
}

pub(super) fn hash_fd(
    file: &File,
    expected: &Observation,
    limit: u64,
) -> Result<(u64, Digest), ProofError> {
    hash_stream(file, expected.size, limit, |handle| {
        (read_metadata(handle)? == *expected)
            .then_some(())
            .ok_or(ProofError::Changed)
    })
}
