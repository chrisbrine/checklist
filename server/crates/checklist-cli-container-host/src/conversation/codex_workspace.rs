//! Recheck the admitted processes and workspace around bounded rollout proof.

use crate::{
    Refusal,
    admission::Admission,
    contained,
    procfs::{Process, Stat},
};
use checklist_cli_codex_rollout as rollout;
use std::{
    collections::BTreeSet,
    fs::File,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};
use uuid::Uuid;

const MISMATCH: Refusal = Refusal::CodexWorkspaceMismatch;

#[derive(Clone)]
pub(crate) struct Directory {
    pub(crate) path: String,
    pub(crate) identity: (u64, u64),
}

#[derive(Clone)]
pub(crate) struct SharedHost(Arc<PinnedHost>);

struct PinnedHost {
    proc: PathBuf,
    parent: (i32, Stat),
    shim: (i32, Stat),
    executable: (u64, u64),
    directories: [Directory; 3],
    repo_bound: bool,
    excluded: Vec<String>,
}

impl SharedHost {
    pub(crate) fn new(
        proc: &Path,
        admission: &Admission<'_>,
        directories: [Directory; 3],
        repo_bound: bool,
        excluded: Vec<String>,
    ) -> Result<Self, Refusal> {
        Ok(Self(Arc::new(PinnedHost {
            proc: proc.to_owned(),
            parent: admission.parent,
            shim: admission.shim,
            executable: Process::new(proc, admission.parent.0).exe_identity()?,
            directories,
            repo_bound,
            excluded,
        })))
    }

    pub(crate) fn check(&self, thread: Uuid) -> Result<(), Refusal> {
        let parent = self.current()?;
        let [approved, observed, _] = &self.0.directories;
        let roots = [approved.path.as_str(), observed.path.as_str()];
        let allowed = if self.0.repo_bound {
            &roots[..]
        } else {
            &roots[1..]
        };
        let excluded: Vec<&str> = self.0.excluded.iter().map(String::as_str).collect();
        let scope = rollout::WorkspaceScope {
            allowed,
            excluded: &excluded,
        };
        let proof = prove_scoped(&parent, thread, scope);
        self.current()?;
        proof
    }

    pub(crate) fn held_threads(&self, deadline: Instant) -> Option<BTreeSet<Uuid>> {
        let parent = self.current().ok()?;
        let home = codex_home(&parent).ok()?;
        let held = rollout::held_threads(parent.descriptors().ok()?, &home, deadline).ok()?;
        self.current().ok()?;
        Some(held)
    }

    pub(crate) fn current(&self) -> Result<Process, Refusal> {
        let pinned = &self.0;
        let parent = Process::new(&pinned.proc, pinned.parent.0);
        let shim = Process::new(&pinned.proc, pinned.shim.0);
        if parent.stat().ok() != Some(pinned.parent.1)
            || shim.stat().ok() != Some(pinned.shim.1)
            || parent.exe_identity().ok() != Some(pinned.executable)
            || !parent.codex_shared_parent().unwrap_or(false)
        {
            return Err(Refusal::UnknownProcess);
        }
        let cwd = &pinned.directories[2];
        if shim.cwd_identity().ok() != Some(cwd.identity) {
            return Err(MISMATCH);
        }
        check_directories([shim.root(), parent.root()], &pinned.directories)?;
        Ok(parent)
    }
}

pub(crate) fn codex_home(process: &Process) -> Result<String, Refusal> {
    match process.environment("CODEX_HOME")? {
        Some(dir) => Ok(dir),
        None => Ok(format!("{}/.codex", super::process_home(process)?)),
    }
}

#[cfg(test)]
pub(crate) fn prove(parent: &Process, thread: Uuid, workspace: &[&str]) -> Result<(), Refusal> {
    prove_scoped(parent, thread, rollout::WorkspaceScope::allow(workspace))
}

fn prove_scoped(
    parent: &Process,
    thread: Uuid,
    scope: rollout::WorkspaceScope<'_>,
) -> Result<(), Refusal> {
    let root = parent.root();
    let check = || {
        let home = codex_home(parent).map_err(|_| rollout::Refusal::Unproven)?;
        let fds = parent
            .descriptors()
            .map_err(|_| rollout::Refusal::Unproven)?;
        rollout::prove_scoped(fds, &home, thread, scope, |path| {
            contained::open_regular(&root, path)
        })
    };
    check().map_err(|refusal| match refusal {
        rollout::Refusal::Missing => Refusal::CodexRolloutMissing,
        rollout::Refusal::Ambiguous => Refusal::AmbiguousSession,
        rollout::Refusal::Unproven => Refusal::CodexRolloutUnproven,
        rollout::Refusal::WorkspaceMismatch => MISMATCH,
    })
}

fn check_directories(roots: [PathBuf; 2], directories: &[Directory; 3]) -> Result<(), Refusal> {
    for (index, directory) in directories.iter().enumerate() {
        if directories[..index]
            .iter()
            .any(|prior| prior.path == directory.path && prior.identity == directory.identity)
        {
            continue;
        }
        for root in &roots {
            check_directory(root, directory)?;
        }
    }
    Ok(())
}

fn check_directory(root: &Path, workspace: &Directory) -> Result<(), Refusal> {
    let dir = contained::open_dir(root, &workspace.path).map_err(|_| MISMATCH)?;
    let meta = File::from(dir).metadata().map_err(|_| MISMATCH)?;
    ((meta.dev(), meta.ino()) == workspace.identity)
        .then_some(())
        .ok_or(MISMATCH)
}

#[cfg(test)]
mod pinned_codex;
