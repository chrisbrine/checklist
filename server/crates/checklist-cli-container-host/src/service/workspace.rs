//! Resolve a container cwd to an approved workspace and retain its observed identity.

mod worktree;

use super::peer;
use crate::admission::{Admission, ProviderKind};
use crate::conversation::codex_workspace::{Directory, SharedHost};
use crate::{Refusal, config::Issuer, contained, procfs::Process};
use checklist_client::commands::{ConflictRoute, ContainerFolder};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::path::{Path, PathBuf};

type Identity = (u64, u64);
const WORKSPACE_BENEATH: u64 = libc::RESOLVE_BENEATH
    | libc::RESOLVE_NO_SYMLINKS
    | libc::RESOLVE_NO_MAGICLINKS
    | libc::RESOLVE_NO_XDEV;

fn dir(path: String, identity: Identity) -> Directory {
    Directory { path, identity }
}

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
        obs: Option<Directory>,
        repo_bound: bool,
    ) -> Self {
        let obs = obs.unwrap_or_else(|| cwd.dir.clone());
        let (path, identity) = (approved.0.to_owned(), approved.1);
        let (observed_path, observed_identity) = (obs.path, obs.identity);
        Self {
            path,
            identity,
            observed_path,
            observed_identity,
            repo_bound,
            shared: None,
            cwd: cwd.dir.clone(),
        }
    }

    pub(crate) fn directory_pins(&self) -> [Directory; 3] {
        let root = dir(self.path.clone(), self.identity);
        let obs = dir(self.observed_path.clone(), self.observed_identity);
        [root, obs, self.cwd.clone()]
    }

    pub(super) fn capture_root(&self) -> Option<(&str, Identity)> {
        if !self.repo_bound {
            return None;
        }
        let inside = self.observed_identity == self.identity
            || child_path(&self.path, &self.observed_path).is_some();
        if inside {
            return Some((&self.path, self.identity));
        }
        Some((&self.observed_path, self.observed_identity))
    }

    pub(super) fn git_capture_allowed(&self) -> bool {
        let ok = |(p, _): (&str, _)| p == self.path || p.starts_with("/workspaces/");
        self.capture_root().is_some_and(ok)
    }

    pub(super) fn folder(
        &self,
        process: &Process,
        container: &str,
        configured: &[(String, String)],
    ) -> Result<ContainerFolder, Refusal> {
        let cwd = Cwd::read(process)?;
        if cwd.dir.path != self.cwd.path || cwd.dir.identity != self.cwd.identity {
            return Err(Refusal::NoWorkspace);
        }
        cwd.bindable_folder(container, configured)
    }

    pub(super) fn bound_folder(&self, folder: ContainerFolder) -> Self {
        let (path, identity) = (folder.path, folder.identity);
        let (observed_path, observed_identity) = (path.clone(), identity);
        let (shared, cwd) = (self.shared.clone(), self.cwd.clone());
        Self {
            path,
            identity,
            observed_path,
            observed_identity,
            repo_bound: true,
            shared,
            cwd,
        }
    }
}

pub(super) fn select(
    proc: &Path,
    adm: &Admission<'_>,
    issuer: &Issuer,
) -> Result<Option<Workspace>, Refusal> {
    let parent = Process::new(proc, adm.parent.0);
    if adm.provider != ProviderKind::Codex || !parent.codex_shared_parent()? {
        return matching(&parent, issuer)?
            .map(Some)
            .ok_or(Refusal::NoWorkspace);
    }
    if !issuer.codex_shared_app_server {
        return Err(Refusal::CodexSharedModeDisabled);
    }
    let Some(mut ws) = matching(&Process::new(proc, adm.shim.0), issuer)? else {
        return Ok(None);
    };
    let (pins, excl) = (ws.directory_pins(), excluded_workspaces(&ws, issuer));
    ws.shared = Some(SharedHost::new(proc, adm, pins, ws.repo_bound, excl)?);
    Ok(Some(ws))
}

pub(super) fn matching(process: &Process, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
    if issuer.workspaces.is_empty() {
        return Ok(None);
    }
    let cwd = Cwd::read(process)?;
    for resolve in [Cwd::exact, Cwd::subdir, Cwd::linked, Cwd::fallback] {
        if let Some(ws) = resolve(&cwd, issuer)? {
            return Ok(Some(ws));
        }
    }
    Err(Refusal::NoWorkspace)
}

/// CL-606: a directory and checkout routes that select different approved workspaces.
pub(crate) type RouteConflict = (String, Vec<ConflictRoute>);

pub(super) fn route_conflict(process: &Process, issuers: &[&Issuer]) -> Option<RouteConflict> {
    let route = |issuer: &&Issuer| {
        let ws = matching(process, issuer).ok()??;
        let kind = if !ws.repo_bound {
            return None;
        } else if ws.observed_identity == ws.identity {
            "exact"
        } else if child_path(&ws.path, &ws.observed_path).is_some() {
            "prefix"
        } else {
            "linked"
        };
        let (issuer, kind, workspace) = (issuer.name.clone(), kind.into(), ws.path);
        Some(ConflictRoute {
            issuer,
            kind,
            workspace,
        })
    };
    let routes: Vec<ConflictRoute> = issuers.iter().filter_map(route).collect();
    let dir = process.cwd().ok()?;
    let differs = !routes.windows(2).all(|p| p[0].workspace == p[1].workspace);
    differs.then_some((dir, routes))
}

pub(super) struct Cwd {
    root: PathBuf,
    dir: Directory,
}

impl Cwd {
    pub(super) fn read(process: &Process) -> Result<Self, Refusal> {
        let (root, dir) = (process.root(), dir(process.cwd()?, process.cwd_identity()?));
        Ok(Self { root, dir })
    }

    fn folder(&self, container: &str) -> Result<ContainerFolder, Refusal> {
        let path = &self.dir.path;
        let same = dir_identity(&self.root, path) == Some(self.dir.identity);
        if !ContainerFolder::valid_path(path) || !same {
            return Err(Refusal::NoWorkspace);
        }
        let (container, path, identity) = (container.into(), path.clone(), self.dir.identity);
        Ok(ContainerFolder {
            container,
            path,
            identity,
        })
    }

    fn bindable_folder(
        &self,
        container: &str,
        cfg: &[(String, String)],
    ) -> Result<ContainerFolder, Refusal> {
        let folder = self.folder(container)?;
        let approved = |root: &str| cfg.iter().any(|(_, path)| path == root);
        let exact = cfg
            .iter()
            .any(|(_, p)| dir_identity(&self.root, p) == Some(folder.identity));
        if exact || worktree::resolve(self, approved).is_some() {
            return Err(Refusal::WorkspaceAlreadyApproved);
        }
        Ok(folder)
    }

    pub(super) fn exact(&self, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
        let id = self.dir.identity;
        let find = |p: &str| {
            (dir_identity(&self.root, p) == Some(id))
                .then(|| Workspace::new(self, (p, id), None, true))
        };
        Self::unique(issuer, find)
    }

    /// Approved root whose open descriptor reaches cwd with `RESOLVE_BENEATH | NO_SYMLINKS | NO_XDEV`.
    pub(super) fn subdir(&self, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
        Self::unique(issuer, |path| {
            let id = self.verify_child(path, child_path(path, &self.dir.path)?)?;
            Some(Workspace::new(self, (path, id), None, true))
        })
    }

    pub(super) fn linked(&self, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
        let ok = |r: &str| issuer.workspaces.iter().any(|p| p == r);
        Ok(worktree::resolve(self, ok))
    }

    pub(super) fn fallback(&self, issuer: &Issuer) -> Result<Option<Workspace>, Refusal> {
        let Some(path) = issuer.workspaces.first() else {
            return Ok(None);
        };
        let id = dir_identity(&self.root, path).ok_or(Refusal::NoWorkspace)?;
        if dir_identity(&self.root, &self.dir.path) != Some(self.dir.identity) {
            return Err(Refusal::NoWorkspace);
        }
        Ok(Some(Workspace::new(self, (path, id), None, false)))
    }

    fn unique(
        issuer: &Issuer,
        f: impl Fn(&str) -> Option<Workspace>,
    ) -> Result<Option<Workspace>, Refusal> {
        let mut matches = issuer.workspaces.iter().filter_map(|p| f(p));
        let first = matches.next();
        matches
            .next()
            .map_or(Ok(first), |_| Err(Refusal::NoWorkspace))
    }

    fn verify_child(&self, path: &str, relative: &str) -> Option<Identity> {
        let root = contained::open_dir(&self.root, path).ok()?;
        self.verify_cwd(root.as_fd(), relative)?;
        peer::identity(root.as_raw_fd()).ok()
    }

    fn verify_cwd(&self, checkout: BorrowedFd<'_>, relative: &str) -> Option<()> {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY;
        let sub = contained::open_at(checkout, relative, flags, WORKSPACE_BENEATH).ok()?;
        (peer::identity(sub.as_raw_fd()).ok()? == self.dir.identity).then_some(())
    }
}

fn excluded_workspaces(ws: &Workspace, issuer: &Issuer) -> Vec<String> {
    if !ws.repo_bound {
        return issuer.workspaces.clone();
    }
    let keep = |p: &&String| {
        let covers = p.as_str() == ws.path
            || p.as_str() == ws.observed_path
            || child_path(p, &ws.path).is_some()
            || child_path(p, &ws.observed_path).is_some();
        !covers && (child_path(&ws.path, p).is_some() || child_path(&ws.observed_path, p).is_some())
    };
    issuer.workspaces.iter().filter(keep).cloned().collect()
}

fn child_path<'a>(root: &str, path: &'a str) -> Option<&'a str> {
    let rest = if root == "/" {
        path.strip_prefix('/')?
    } else {
        path.strip_prefix(root)?.strip_prefix('/')?
    };
    (!rest.is_empty()).then_some(rest)
}

pub(super) fn dir_identity(root: &Path, path: &str) -> Option<Identity> {
    peer::identity(contained::open_dir(root, path).ok()?.as_raw_fd()).ok()
}

#[cfg(test)]
mod tests;
