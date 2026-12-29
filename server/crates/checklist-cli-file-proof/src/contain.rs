#[cfg(unix)]
mod dir;
#[cfg(unix)]
mod open;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
use unix as platform;
#[cfg(windows)]
use windows as platform;

use crate::envelope::EntryKind;
use crate::error::ProofError;
use checklist_domain::identity::Digest;
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::Read,
    path::{Path, PathBuf},
};
use uuid::Uuid;

const MAX_SAFE_BYTES: u64 = 9_007_199_254_740_991;
const CHUNK_BYTES: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HashedEntry {
    pub kind: EntryKind,
    pub name: String,
    pub size: i64,
    pub sha256: Digest,
}

impl HashedEntry {
    fn build(
        kind: EntryKind,
        name: String,
        size: u64,
        sha256: Digest,
    ) -> Result<Self, ProofError> {
        Ok(Self {
            kind,
            name,
            size: checked_size(size)?,
            sha256,
        })
    }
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
        let (clean_path, descriptor, pin) = platform::open_root_pin(path)?;
        let actual = workspace_fingerprint(root_ref, pin.0, pin.1)?;
        if actual != expected_fingerprint {
            return Err(ProofError::RootMismatch);
        }
        Ok(Self {
            path: clean_path,
            descriptor,
            pin,
        })
    }

    pub(crate) fn verify(&self) -> Result<(), ProofError> {
        let (_, _, current_pin) = platform::open_root_pin(&self.path)?;
        if current_pin != self.pin {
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
                self.hash_dir(None, name, limits)?
            }
            (EntryKind::Directory, RelativeTarget::Nested { relative, name }) => {
                self.hash_dir(Some(&relative), name, limits)?
            }
        };
        self.verify()?;
        Ok(hashed)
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
}

struct DirHashState {
    limits: HashLimits,
    entries: usize,
    total_bytes: u64,
    context: Context,
}

impl DirHashState {
    fn new(limits: HashLimits) -> Self {
        let mut context = Context::new(&SHA256);
        context.update(b"checklist-dir-v1\0");
        Self {
            limits,
            entries: 0,
            total_bytes: 0,
            context,
        }
    }

    fn check_depth(&self, depth: usize, max_dir_depth: usize) -> Result<(), ProofError> {
        if depth > max_dir_depth {
            return Err(ProofError::TooLarge);
        }
        Ok(())
    }

    fn remaining_file_budget(&self, max_dir_bytes: u64) -> Result<u64, ProofError> {
        let remaining = max_dir_bytes
            .checked_sub(self.total_bytes)
            .ok_or(ProofError::TooLarge)?;
        Ok(remaining.min(self.limits.max_file_bytes))
    }

    fn record_file(
        &mut self,
        rel: &str,
        size: u64,
        digest: Digest,
        max_dir_bytes: u64,
    ) -> Result<(), ProofError> {
        self.total_bytes = self
            .total_bytes
            .checked_add(size)
            .filter(|&total| total <= max_dir_bytes)
            .ok_or(ProofError::TooLarge)?;
        self.context
            .update(format!("f\0{rel}\0{size}\0{digest}\n").as_bytes());
        Ok(())
    }

    fn record_dir(&mut self, rel: &str) {
        self.context.update(format!("d\0{rel}\0\n").as_bytes());
    }

    fn finish(self) -> Result<(u64, Digest), ProofError> {
        let digest =
            Digest::from_slice(self.context.finish().as_ref()).map_err(|_| ProofError::Signing)?;
        Ok((self.total_bytes, digest))
    }
}

fn hash_stream(
    mut file: &File,
    expected_size: u64,
    limit: u64,
    verify_meta: impl Fn(&File) -> Result<(), ProofError>,
) -> Result<(u64, Digest), ProofError> {
    if expected_size > limit.min(MAX_SAFE_BYTES) {
        return Err(ProofError::TooLarge);
    }
    verify_meta(file)?;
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
            .filter(|&n| n <= expected_size)
            .ok_or(ProofError::Changed)?;
        context.update(&buf[..count]);
    }
    if read_total != expected_size {
        return Err(ProofError::Changed);
    }
    verify_meta(file)?;
    let digest = Digest::from_slice(context.finish().as_ref()).map_err(|_| ProofError::Signing)?;
    Ok((read_total, digest))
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

fn nested_target(parts: &[&str]) -> Result<RelativeTarget, ProofError> {
    let leaf = *parts.last().ok_or(ProofError::OutsideWorkspace)?;
    validate_label(leaf)?;
    Ok(RelativeTarget::Nested {
        relative: parts.join("/"),
        name: leaf.to_owned(),
    })
}

fn checked_size(size: u64) -> Result<i64, ProofError> {
    if size > MAX_SAFE_BYTES {
        return Err(ProofError::TooLarge);
    }
    i64::try_from(size).map_err(|_| ProofError::TooLarge)
}
