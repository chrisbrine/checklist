//! Explicit `.git` directory boundary checks and `.git/index` digest/size guard.

use super::{hash_file, sha};
use crate::source_capture::{
    git::Git,
    paths::{EntryKind, Leaf, Observation, refused},
};
use checklist_domain::source_capture::{MAX_GIT_INDEX_BYTES, SourceLimitDetails, limit_error};
use std::{fs::File, io};

const FORBIDDEN_FILES: [&str; 3] = [
    ".git/commondir",
    ".git/objects/info/alternates",
    ".git/objects/info/http-alternates",
];
const METADATA_FILES: [&str; 3] = [".git/HEAD", ".git/config", ".git/info/exclude"];

pub(super) fn git_boundary(root: &File, git: &Git) -> io::Result<(String, Option<Observation>)> {
    reject_forbidden_files(root)?;
    require_regular_metadata(root)?;
    reject_external_config(root, git)?;
    hash_git_index(root)
}

fn reject_forbidden_files(root: &File) -> io::Result<()> {
    for path in FORBIDDEN_FILES {
        match Leaf::at(root, path).and_then(|leaf| leaf.stat()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
        }
    }
    Ok(())
}

fn require_regular_metadata(root: &File) -> io::Result<()> {
    for path in METADATA_FILES {
        match Leaf::at(root, path).and_then(|leaf| leaf.stat()) {
            Ok(stat) if stat.kind() == EntryKind::File && stat.links == 1 => {}
            Err(error) if path == ".git/info/exclude" && error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
        }
    }
    Ok(())
}

fn reject_external_config(root: &File, git: &Git) -> io::Result<()> {
    let configs = git.run(
        root,
        &[
            "config",
            "--local",
            "--no-includes",
            "--null",
            "--name-only",
            "--list",
        ],
    )?;
    if configs.split(|byte| *byte == 0).any(is_external_config_key) {
        return Err(refused("SOURCE_GIT_CONFIGURATION_OUTSIDE_SCOPE"));
    }
    Ok(())
}

fn is_external_config_key(key: &[u8]) -> bool {
    key.starts_with(b"include.")
        || key.starts_with(b"includeif.")
        || (key.starts_with(b"remote.")
            && (key.ends_with(b".promisor") || key.ends_with(b".partialclonefilter")))
        || matches!(
            key,
            b"core.worktree" | b"core.excludesfile" | b"core.attributesfile" | b"core.splitindex"
        )
}

fn hash_git_index(root: &File) -> io::Result<(String, Option<Observation>)> {
    let index = Leaf::at(root, ".git/index")?;
    match index.stat() {
        Ok(stat) if stat.kind() == EntryKind::File && stat.links == 1 => {
            if stat.size > MAX_GIT_INDEX_BYTES {
                return Err(limit_error(SourceLimitDetails::git_index_bytes(stat.size)));
            }
            let digest = hash_file(&index, &stat, io::sink())?;
            Ok((digest, Some(stat)))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok((sha(&[]), None)),
        _ => Err(refused("SOURCE_PATH_OUTSIDE_SCOPE")),
    }
}
