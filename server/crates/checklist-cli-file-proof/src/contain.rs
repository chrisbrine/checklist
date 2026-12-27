mod dir;
mod open;

use crate::envelope::EntryKind;
use crate::error::ProofError;
use checklist_domain::identity::Digest;
use open::{Observation, open_beneath, open_canonical_root, pin_leaf, read_metadata, to_cstring};
use ring::digest::{Context, SHA256};
use std::{
    fs::File,
    io::Read,
    path::{Component, Path, PathBuf},
};
use uuid::Uuid;

const MAX_SAFE_BYTES: u64 = 9_007_199_254_740_991;
const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HashLimits {
    pub max_file_bytes: u64,
    pub max_dir_bytes: u64,
    pub max_dir_entries: usize,
    pub max_dir_depth: usize,
}

impl Default for HashLimits {
    fn default() -> Self {
        Self {
            max_file_bytes: 10 * 1024 * 1024 * 1024,
            max_dir_bytes: 2 * 1024 * 1024 * 1024,
            max_dir_entries: 10_000,
            max_dir_depth: 32,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HashedEntry {
    pub(crate) kind: EntryKind,
    pub(crate) name: String,
    pub(crate) size: i64,
    pub(crate) sha256: Digest,
}

/// Canonical workspace root fingerprint matching `checklist-store-owner-service`.
pub fn workspace_fingerprint(
    root_ref: Uuid,
    device: u64,
    inode: u64,
) -> Result<Digest, ProofError> {
    if root_ref.is_nil() || inode == 0 {
        return Err(ProofError::RootMismatch);
    }
    Digest::canonical(&(
        "checklist-cli-workspace-v1",
        root_ref,
        device.to_string(),
        inode.to_string(),
    ))
    .map_err(|_| ProofError::Signing)
}

pub(crate) struct PinnedRoot {
    path: PathBuf,
    descriptor: File,
    pin: (u64, u64),
}

enum RelativeTarget {
    Root { name: String },
    Nested { relative: String, name: String },
}

impl PinnedRoot {
    pub(crate) fn open(
        path: &Path,
        root_ref: Uuid,
        expected_fingerprint: Digest,
    ) -> Result<Self, ProofError> {
        let descriptor = open_canonical_root(path)?;
        let info = read_metadata(&descriptor).map_err(|_| ProofError::RootMismatch)?;
        if info.file_type() != libc::S_IFDIR {
            return Err(ProofError::RootMismatch);
        }
        let actual = workspace_fingerprint(root_ref, info.device, info.inode)?;
        if actual != expected_fingerprint {
            return Err(ProofError::RootMismatch);
        }
        Ok(Self {
            path: path.to_path_buf(),
            descriptor,
            pin: (info.device, info.inode),
        })
    }

    pub(crate) fn verify(&self) -> Result<(), ProofError> {
        let current = open_canonical_root(&self.path)?;
        let info = read_metadata(&current).map_err(|_| ProofError::RootMismatch)?;
        if (info.device, info.inode) != self.pin || info.file_type() != libc::S_IFDIR {
            return Err(ProofError::RootMismatch);
        }
        Ok(())
    }

    pub(crate) fn hash_entry(
        &self,
        target: &Path,
        kind: EntryKind,
        limits: HashLimits,
    ) -> Result<HashedEntry, ProofError> {
        self.verify()?;
        let resolved = self.resolve_relative(target, kind)?;
        let hashed = match (kind, resolved) {
            (EntryKind::File, RelativeTarget::Nested { relative, name }) => {
                self.hash_regular(&relative, name, limits)?
            }
            (EntryKind::File, RelativeTarget::Root { .. }) => {
                return Err(ProofError::UnsupportedKind);
            }
            (EntryKind::Directory, RelativeTarget::Root { name }) => {
                self.hash_root_dir(name, limits)?
            }
            (EntryKind::Directory, RelativeTarget::Nested { relative, name }) => {
                self.hash_nested_dir(&relative, name, limits)?
            }
        };
        self.verify()?;
        Ok(hashed)
    }

    fn resolve_relative(&self, target: &Path, kind: EntryKind) -> Result<RelativeTarget, ProofError> {
        let stripped = if target.is_absolute() {
            target
                .strip_prefix(&self.path)
                .map_err(|_| ProofError::OutsideWorkspace)?
        } else {
            target
        };
        let mut parts = Vec::new();
        for component in stripped.components() {
            push_component(component, &mut parts)?;
        }
        if parts.is_empty() {
            return self.resolve_root_target(kind);
        }
        let leaf = *parts.last().ok_or(ProofError::OutsideWorkspace)?;
        validate_label(leaf)?;
        Ok(RelativeTarget::Nested {
            relative: parts.join("/"),
            name: leaf.to_owned(),
        })
    }

    fn resolve_root_target(&self, kind: EntryKind) -> Result<RelativeTarget, ProofError> {
        if kind != EntryKind::Directory {
            return Err(ProofError::UnsupportedKind);
        }
        let name = self
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(ProofError::RootMismatch)?;
        validate_label(name)?;
        Ok(RelativeTarget::Root {
            name: name.to_owned(),
        })
    }

    fn hash_regular(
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
        Ok(HashedEntry {
            kind: EntryKind::File,
            name,
            size: checked_size(size)?,
            sha256,
        })
    }

    fn hash_root_dir(&self, name: String, limits: HashLimits) -> Result<HashedEntry, ProofError> {
        let dir = open_beneath(
            &self.descriptor,
            c".",
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NONBLOCK,
        )?;
        let (size, sha256) = dir::hash_directory(&dir, self.pin.0, limits)?;
        Ok(HashedEntry {
            kind: EntryKind::Directory,
            name,
            size: checked_size(size)?,
            sha256,
        })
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
        let (size, sha256) = dir::hash_directory(&dir, self.pin.0, limits)?;
        if read_metadata(&pin_leaf(&self.descriptor, &crel)?)? != expected {
            return Err(ProofError::Changed);
        }
        Ok(HashedEntry {
            kind: EntryKind::Directory,
            name,
            size: checked_size(size)?,
            sha256,
        })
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

fn hash_fd(
    mut file: &File,
    expected: &Observation,
    limit: u64,
) -> Result<(u64, Digest), ProofError> {
    if expected.size > limit.min(MAX_SAFE_BYTES) {
        return Err(ProofError::TooLarge);
    }
    if read_metadata(file)? != *expected {
        return Err(ProofError::Changed);
    }
    let mut context = Context::new(&SHA256);
    let mut buf = vec![0_u8; CHUNK_BYTES];
    let mut read_total = 0_u64;
    loop {
        let count = file.read(&mut buf).map_err(|_| ProofError::Changed)?;
        if count == 0 {
            break;
        }
        read_total = read_total
            .checked_add(count as u64)
            .filter(|&n| n <= expected.size)
            .ok_or(ProofError::Changed)?;
        context.update(&buf[..count]);
    }
    if read_total != expected.size || read_metadata(file)? != *expected {
        return Err(ProofError::Changed);
    }
    let digest = Digest::from_slice(context.finish().as_ref()).map_err(|_| ProofError::Signing)?;
    Ok((read_total, digest))
}

pub(crate) fn validate_label(value: &str) -> Result<(), ProofError> {
    let valid = !value.trim().is_empty()
        && value != "."
        && value != ".."
        && value.len() <= 200
        && !value
            .chars()
            .any(|ch| matches!(ch, '/' | '\\') || ch.is_control());
    if !valid {
        return Err(ProofError::InvalidRequest("invalid file or folder name"));
    }
    Ok(())
}

fn push_component<'a>(component: Component<'a>, parts: &mut Vec<&'a str>) -> Result<(), ProofError> {
    match component {
        Component::Normal(part) => {
            let text = part.to_str().ok_or(ProofError::OutsideWorkspace)?;
            if text.is_empty() || text.contains('\0') {
                return Err(ProofError::OutsideWorkspace);
            }
            parts.push(text);
            Ok(())
        }
        Component::CurDir => Ok(()),
        Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
            Err(ProofError::OutsideWorkspace)
        }
    }
}

fn checked_size(size: u64) -> Result<i64, ProofError> {
    if size > MAX_SAFE_BYTES {
        return Err(ProofError::TooLarge);
    }
    i64::try_from(size).map_err(|_| ProofError::TooLarge)
}
