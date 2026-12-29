//! Windows deterministic directory walker and handle hashing for file proof containment.

use super::super::{DirHashState, HashLimits, hash_stream};
use super::map_open_err;
use crate::error::ProofError;
use checklist_cli_host::win32::fs::{self as win_fs, WinFileInfo};
use checklist_domain::identity::Digest;
use std::{
    fs::{self, File},
    path::Path,
};

pub(super) fn hash_directory(
    dir: &File,
    volume: u64,
    limits: HashLimits,
) -> Result<(u64, Digest), ProofError> {
    let before = win_fs::file_info(dir).map_err(|_| ProofError::UnsupportedKind)?;
    if !before.is_dir() || before.volume_serial != volume {
        return Err(ProofError::UnsupportedKind);
    }
    let mut walk = DirWalk {
        volume,
        state: DirHashState::new(limits),
    };
    walk.visit(dir, "", 0)?;
    if win_fs::file_info(dir).map_err(|_| ProofError::Changed)? != before {
        return Err(ProofError::Changed);
    }
    walk.state.finish()
}

struct DirWalk {
    volume: u64,
    state: DirHashState,
}

impl DirWalk {
    fn visit(&mut self, dir: &File, prefix: &str, depth: usize) -> Result<(), ProofError> {
        self.state.check_depth(depth, self.state.limits.max_dir_depth)?;
        let dir_path = win_fs::final_path(dir).map_err(|_| ProofError::Changed)?;
        let names = self.collect_sorted_names(&dir_path)?;
        for name in names {
            self.visit_child(&dir_path, prefix, depth, &name)?;
        }
        Ok(())
    }

    fn collect_sorted_names(&mut self, dir_path: &Path) -> Result<Vec<String>, ProofError> {
        let mut names = Vec::new();
        for entry in fs::read_dir(dir_path).map_err(|_| ProofError::Changed)? {
            let name = entry
                .map_err(|_| ProofError::Changed)?
                .file_name()
                .into_string()
                .map_err(|_| ProofError::OutsideWorkspace)?;
            if name.is_empty() || name.contains(['/', '\\', '\0']) {
                return Err(ProofError::OutsideWorkspace);
            }
            names.push(name);
            if self.state.entries + names.len() > self.state.limits.max_dir_entries {
                return Err(ProofError::TooLarge);
            }
        }
        self.state.entries += names.len();
        names.sort_by(|a, b| a.as_bytes().cmp(b.as_bytes()));
        Ok(names)
    }

    fn visit_child(
        &mut self,
        dir_path: &Path,
        prefix: &str,
        depth: usize,
        name: &str,
    ) -> Result<(), ProofError> {
        let rel = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let child_path = dir_path.join(name);
        let probe = win_fs::open_nofollow(&child_path, false).map_err(|_| ProofError::Changed)?;
        let info = win_fs::file_info(&probe).map_err(|_| ProofError::UnsupportedKind)?;
        if info.volume_serial != self.volume {
            return Err(ProofError::OutsideWorkspace);
        }
        if info.is_reparse_point() {
            return Err(ProofError::SymlinkEscape);
        }
        if info.is_dir() {
            return self.visit_child_dir(&probe, &rel, depth, info);
        }
        self.visit_child_file(&child_path, &rel, &info)
    }

    fn visit_child_dir(
        &mut self,
        probe: &File,
        rel: &str,
        depth: usize,
        info: WinFileInfo,
    ) -> Result<(), ProofError> {
        self.state.record_dir(rel);
        self.visit(probe, rel, depth + 1)?;
        if win_fs::file_info(probe).map_err(|_| ProofError::Changed)? != info {
            return Err(ProofError::Changed);
        }
        Ok(())
    }

    fn visit_child_file(
        &mut self,
        child_path: &Path,
        rel: &str,
        info: &WinFileInfo,
    ) -> Result<(), ProofError> {
        if !info.is_regular_file() || info.links != 1 {
            return Err(ProofError::UnsupportedKind);
        }
        let max_dir_bytes = self.state.limits.max_dir_bytes;
        let cap = self.state.remaining_file_budget(max_dir_bytes)?;
        let file = win_fs::open_nofollow(child_path, true).map_err(map_open_err)?;
        let (size, digest) = hash_handle(&file, info, cap)?;
        self.state.record_file(rel, size, digest, max_dir_bytes)
    }
}

pub(super) fn hash_handle(
    file: &File,
    expected: &WinFileInfo,
    limit: u64,
) -> Result<(u64, Digest), ProofError> {
    hash_stream(file, expected.size, limit, |handle| {
        let current = win_fs::file_info(handle).map_err(|_| ProofError::Changed)?;
        (current == *expected)
            .then_some(())
            .ok_or(ProofError::Changed)
    })
}
