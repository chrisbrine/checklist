//! Read-only container CLI channel helpers: socket path, workspace resolution and
//! deterministic per-workspace conversation ID.

use super::{
    peer,
    workspace::{self, Workspace},
};
use crate::{
    Refusal,
    config::{Config, Issuer},
    contained,
    procfs::Process,
};
use std::{
    os::fd::{AsFd, AsRawFd},
    path::Path,
};
use uuid::Uuid;

/// Deterministic conversation UUID for read-only CLI calls in one container and workspace.
pub(super) fn conversation_id(container: &str, workspace: &str) -> Uuid {
    let key = format!("checklist-container-ro:{container}:{workspace}");
    let digest = ring::digest::digest(&ring::digest::SHA256, key.as_bytes());
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest.as_ref()[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

/// Resolve the issuer and approved workspace for an already-admitted read-only shim.
/// Checks exact workspace roots across all container issuers first, then verified
/// subdirectories; refuses if two issuers match different workspace roots.
pub(super) fn select_issuer_workspace<'a>(
    proc: &Path,
    config: &'a Config,
    shim_pid: i32,
    container: &str,
) -> Result<(&'a Issuer, Workspace), Refusal> {
    let shim = Process::new(proc, shim_pid);
    let issuers: Vec<&Issuer> = config
        .issuers
        .iter()
        .filter(|issuer| issuer.container == container)
        .collect();
    if let Some(found) = first_unique(&issuers, |issuer| workspace::matching(&shim, issuer))? {
        return Ok(found);
    }
    first_unique(&issuers, |issuer| workspace_by_prefix(&shim, issuer))?
        .ok_or(Refusal::NoWorkspace)
}

fn first_unique<'a>(
    issuers: &[&'a Issuer],
    find: impl Fn(&Issuer) -> Result<Option<Workspace>, Refusal>,
) -> Result<Option<(&'a Issuer, Workspace)>, Refusal> {
    let mut chosen: Option<(&'a Issuer, Workspace)> = None;
    for &issuer in issuers {
        let Some(ws) = find(issuer)? else {
            continue;
        };
        let same = chosen
            .as_ref()
            .is_some_and(|(_, existing)| existing.path == ws.path && existing.identity == ws.identity);
        if chosen.is_some() && !same {
            return Err(Refusal::NoWorkspace);
        }
        if chosen.is_none() {
            chosen = Some((issuer, ws));
        }
    }
    Ok(chosen)
}

/// Verify that the process's actual open `cwd` descriptor resolves beneath an approved
/// workspace root with `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV` and
/// matches `process.cwd_identity()`.
pub(super) fn workspace_by_prefix(
    process: &Process,
    issuer: &Issuer,
) -> Result<Option<Workspace>, Refusal> {
    let (cwd, cwd_id, root) = (process.cwd()?, process.cwd_identity()?, process.root());
    let mut matches = issuer
        .workspaces
        .iter()
        .filter_map(|path| match_subdir(&root, &cwd, cwd_id, path));
    match (matches.next(), matches.next()) {
        (Some(workspace), None) => Ok(Some(workspace)),
        (None, _) => Ok(None),
        _ => Err(Refusal::NoWorkspace),
    }
}

fn match_subdir(root: &Path, cwd: &str, cwd_id: (u64, u64), path: &str) -> Option<Workspace> {
    let rest = cwd.strip_prefix(path)?.strip_prefix('/')?;
    if rest.is_empty() {
        return None;
    }
    let resolve = libc::RESOLVE_BENEATH
        | libc::RESOLVE_NO_SYMLINKS
        | libc::RESOLVE_NO_MAGICLINKS
        | libc::RESOLVE_NO_XDEV;
    let dir = contained::open_dir(root, path).ok()?;
    let sub = contained::open_at(dir.as_fd(), rest, libc::O_RDONLY | libc::O_DIRECTORY, resolve).ok()?;
    (peer::identity(sub.as_raw_fd()).ok()? == cwd_id).then(|| {
        Some(Workspace {
            path: path.to_owned(),
            identity: peer::identity(dir.as_raw_fd()).ok()?,
            shared: None,
        })
    })?
}
