//! Resolve a container cwd to an approved workspace and retain its observed identity.

mod worktree;

use super::peer;
use crate::{
    Refusal,
    admission::{Admission, ProviderKind},
    config::Issuer,
    contained,
    conversation::codex_workspace::{Directory, SharedHost},
    procfs::Process,
};
use checklist_client::commands::{ConflictRoute, ContainerFolder};
use std::{
    os::fd::{AsFd, BorrowedFd},
    path::{Path, PathBuf},
};

type Identity = (u64, u64);
const WORKSPACE_BENEATH: u64 = libc::RESOLVE_BENEATH
    | libc::RESOLVE_NO_SYMLINKS
    | libc::RESOLVE_NO_MAGICLINKS
    | libc::RESOLVE_NO_XDEV;

pub(crate) struct Workspace {
    pub(super) path: String,
    pub(super) identity: Identity,
    pub(super) observed_path: String,
    pub(super) observed_identity: Identity,
    pub(super) repo_bound: bool,
    pub(super) shared: Option<SharedHost>,
    cwd: Directory,
}

impl Workspace {
    fn new(
        cwd: &Cwd,
        approved: (&str, Identity),
        observed: Option<Directory>,
        repo_bound: bool,
    ) -> Self {
        let observed = observed.unwrap_or_else(|| cwd.dir.clone());
        Self {
            path: approved.0.to_owned(),
            identity: approved.1,
            observed_path: observed.path,
            observed_identity: observed.identity,
            repo_bound,
            shared: None,
            cwd: cwd.dir.clone(),
        }
    }

    pub(crate) fn directory_pins(&self) -> [Directory; 3] {
        [
            Directory {
                path: self.path.clone(),
                identity: self.identity,
            },
            Directory {
                path: self.observed_path.clone(),
                identity: self.observed_identity,
            },
            self.cwd.clone(),
        ]
    }

    pub(super) fn capture_root(&self) -> Option<(&str, Identity)> {
        if !self.repo_bound {
            return None;
        }
        if self.observed_identity == self.identity
            || child_path(&self.path, &self.observed_path).is_some()
        {
            return Some((&self.path, self.identity));
        }
        Some((&self.observed_path, self.observed_identity))
    }

    pub(super) fn git_capture_allowed(&self) -> bool {
        self.capture_root()
            .is_some_and(|(path, _)| path == self.path || path.starts_with("/workspaces/"))
    }

    /// The bindable folder of the provider's current `cwd`, which must still be the one
    /// that admitted this channel.
    pub(super) fn folder(
        &self,
        cwd: Cwd,
        container: &str,
        configured: &[(String, String)],
    ) -> Result<ContainerFolder, Refusal> {
        if cwd.dir.path != self.cwd.path || cwd.dir.identity != self.cwd.identity {
            return Err(Refusal::NoWorkspace);
        }
        cwd.bindable_folder(container, configured)
    }

    pub(super) fn bound_folder(&self, folder: ContainerFolder) -> Self {
        Self {
            observed_path: folder.path.clone(),
            path: folder.path,
            identity: folder.identity,
            observed_identity: folder.identity,
            repo_bound: true,
            shared: self.shared.clone(),
            cwd: self.cwd.clone(),
        }
    }
}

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
    let excluded = excluded_workspaces(&workspace, issuer);
    workspace.shared = Some(SharedHost::new(
        proc,
        admission,
        workspace.directory_pins(),
        workspace.repo_bound,
        excluded,
    )?);
    Ok(Some(workspace))
}

pub(super) fn matching(process: &Process, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
    if issuer.workspaces.is_empty() {
        return Ok(None);
    }
    let cwd = Cwd::read(process)?;
    for resolve in [Cwd::exact, Cwd::subdir, Cwd::linked, Cwd::fallback] {
        if let Some(workspace) = resolve(&cwd, issuer)? {
            return Ok(Some(workspace));
        }
    }
    Err(Refusal::NoWorkspace)
}

/// CL-606: the checkout routes that the provider configurations of one container give
/// this cwd, when they select different approved workspaces. Every route keeps working.
/// A directory and the checkout routes that select different approved workspaces (CL-606).
pub(crate) type RouteConflict = (String, Vec<ConflictRoute>);

pub(super) fn route_conflict(process: &Process, issuers: &[&Issuer]) -> Option<RouteConflict> {
    let routes: Vec<ConflictRoute> = issuers
        .iter()
        .filter_map(|issuer| {
            let ws = matching(process, issuer)
                .ok()
                .flatten()
                .filter(|ws| ws.repo_bound)?;
            let kind = if ws.observed_identity == ws.identity {
                "exact"
            } else if child_path(&ws.path, &ws.observed_path).is_some() {
                "prefix"
            } else {
                "linked"
            };
            Some(ConflictRoute { issuer: issuer.name.clone(), kind: kind.into(), workspace: ws.path })
        })
        .collect();
    let dir = process.cwd().ok()?;
    (!routes.windows(2).all(|pair| pair[0].workspace == pair[1].workspace))
        .then_some((dir, routes))
}

pub(super) struct Cwd {
    pub(super) root: PathBuf,
    pub(super) dir: Directory,
}

impl Cwd {
    pub(super) fn read(process: &Process) -> Result<Self, Refusal> {
        Ok(Self {
            root: process.root(),
            dir: Directory {
                path: process.cwd()?,
                identity: process.cwd_identity()?,
            },
        })
    }

    fn folder(&self, container: &str) -> Result<ContainerFolder, Refusal> {
        let path = &self.dir.path;
        if !ContainerFolder::valid_path(path)
            || dir_identity(&self.root, path) != Some(self.dir.identity)
        {
            return Err(Refusal::NoWorkspace);
        }
        Ok(ContainerFolder {
            container: container.into(),
            path: path.clone(),
            identity: self.dir.identity,
        })
    }

    fn bindable_folder(
        &self,
        container: &str,
        configured: &[(String, String)],
    ) -> Result<ContainerFolder, Refusal> {
        let folder = self.folder(container)?;
        let approved = |root: &str| configured.iter().any(|(_, path)| path == root);
        if configured
            .iter()
            .any(|(_, path)| dir_identity(&self.root, path) == Some(folder.identity))
            || worktree::resolve(self, approved).is_some()
        {
            return Err(Refusal::WorkspaceAlreadyApproved);
        }
        Ok(folder)
    }

    pub(super) fn exact(&self, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
        let identity = self.dir.identity;
        Self::unique(issuer, |path| {
            (dir_identity(&self.root, path) == Some(identity))
                .then(|| Workspace::new(self, (path, identity), None, true))
        })
    }

    /// The approved root whose open descriptor reaches this cwd beneath it, with
    /// `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_XDEV` and the same identity.
    pub(super) fn subdir(&self, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
        Self::unique(issuer, |path| {
            let relative = child_path(path, &self.dir.path)?;
            let identity = self.verify_child(path, relative)?;
            Some(Workspace::new(self, (path, identity), None, true))
        })
    }

    pub(super) fn linked(&self, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
        Ok(worktree::resolve(self, |root| {
            issuer.workspaces.iter().any(|path| path == root)
        }))
    }

    pub(super) fn fallback(&self, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
        let Some(path) = issuer.workspaces.first() else {
            return Ok(None);
        };
        let identity = dir_identity(&self.root, path).ok_or(Refusal::NoWorkspace)?;
        if dir_identity(&self.root, &self.dir.path) != Some(self.dir.identity) {
            return Err(Refusal::NoWorkspace);
        }
        Ok(Some(Workspace::new(self, (path, identity), None, false)))
    }

    fn unique(
        issuer: &Issuer,
        match_path: impl Fn(&str) -> Option<Workspace>,
    ) -> Result<Option<Workspace>, Refusal> {
        let mut matches = issuer.workspaces.iter().filter_map(|path| match_path(path));
        let first = matches.next();
        if matches.next().is_some() {
            return Err(Refusal::NoWorkspace);
        }
        Ok(first)
    }

    fn verify_child(&self, path: &str, relative: &str) -> Option<Identity> {
        let root = contained::open_dir(&self.root, path).ok()?;
        self.verify_cwd(root.as_fd(), relative)?;
        peer::identity(root.as_fd()).ok()
    }

    fn verify_cwd(&self, checkout: BorrowedFd<'_>, relative: &str) -> Option<()> {
        let sub = contained::open_at(
            checkout,
            relative,
            libc::O_RDONLY | libc::O_DIRECTORY,
            WORKSPACE_BENEATH,
        )
        .ok()?;
        (peer::identity(sub.as_fd()).ok()? == self.dir.identity).then_some(())
    }
}

fn excluded_workspaces(workspace: &Workspace, issuer: &Issuer) -> Vec<String> {
    if !workspace.repo_bound {
        return issuer.workspaces.clone();
    }
    issuer
        .workspaces
        .iter()
        .filter(|path| {
            let covers_selected = path.as_str() == workspace.path
                || path.as_str() == workspace.observed_path
                || child_path(path, &workspace.path).is_some()
                || child_path(path, &workspace.observed_path).is_some();
            !covers_selected
                && (child_path(&workspace.path, path).is_some()
                    || child_path(&workspace.observed_path, path).is_some())
        })
        .cloned()
        .collect()
}

fn child_path<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    if root == "/" {
        return path.strip_prefix('/').filter(|rest| !rest.is_empty());
    }
    path.strip_prefix(root)?
        .strip_prefix('/')
        .filter(|rest| !rest.is_empty())
}

pub(super) fn dir_identity(root: &Path, path: &str) -> Option<Identity> {
    peer::identity(contained::open_dir(root, path).ok()?.as_fd()).ok()
}

#[cfg(test)]
mod tests;
