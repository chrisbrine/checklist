//! Select an approved root by kernel directory identity.

use super::peer;
use crate::{
    Refusal,
    admission::{Admission, ProviderKind},
    config::Issuer,
    contained,
    conversation::codex_workspace::SharedHost,
    procfs::Process,
};
use std::{os::fd::AsRawFd, path::Path};

pub(super) struct Workspace {
    pub(super) path: String,
    pub(super) identity: (u64, u64),
    pub(super) shared: Option<SharedHost>,
}

/// No workspace means credential-free discovery. Only the configured app-server
/// launch can admit this kind of channel.
pub(super) fn select(
    proc: &Path,
    admission: &Admission<'_>,
    issuer: &Issuer,
) -> Result<Option<Workspace>, Refusal> {
    let parent = Process::new(proc, admission.parent.0);
    if admission.provider != ProviderKind::Codex || !parent.codex_shared_parent()? {
        return matching(&parent, issuer)?
            .map(Some)
            .ok_or(Refusal::NoWorkspace);
    }
    if !issuer.codex_shared_app_server {
        return Err(Refusal::CodexSharedModeDisabled);
    }
    let shim = Process::new(proc, admission.shim.0);
    let Some(mut workspace) = matching(&shim, issuer)? else {
        return Ok(None);
    };
    workspace.shared = Some(SharedHost::new(proc, admission)?);
    Ok(Some(workspace))
}

pub(super) fn matching(process: &Process, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
    let identity = process.cwd_identity()?;
    let root = process.root();
    let mut matches = issuer.workspaces.iter().filter(|path| {
        contained::open_dir(&root, path)
            .and_then(|dir| peer::identity(dir.as_raw_fd()))
            .is_ok_and(|id| id == identity)
    });
    match (matches.next(), matches.next()) {
        (Some(path), None) => Ok(Some(Workspace {
            path: path.clone(),
            identity,
            shared: None,
        })),
        (None, _) => Ok(None),
        _ => Err(Refusal::NoWorkspace),
    }
}

#[cfg(test)]
mod tests;
