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
    time::Instant,
};
use uuid::Uuid;

const MISMATCH: Refusal = Refusal::CodexWorkspaceMismatch;

#[derive(Clone)]
pub(crate) struct SharedHost {
    proc: PathBuf,
    parent: (i32, Stat),
    shim: (i32, Stat),
    executable: (u64, u64),
}

impl SharedHost {
    pub(crate) fn new(proc: &Path, admission: &Admission<'_>) -> Result<Self, Refusal> {
        Ok(Self {
            proc: proc.to_owned(),
            parent: admission.parent,
            shim: admission.shim,
            executable: Process::new(proc, admission.parent.0).exe_identity()?,
        })
    }

    pub(crate) fn check(
        &self,
        thread: Uuid,
        workspace: &str,
        identity: (u64, u64),
    ) -> Result<(), Refusal> {
        let parent = self.current(workspace, identity)?;
        let proof = prove(&parent, thread, workspace);
        self.current(workspace, identity)?;
        proof
    }

    pub(crate) fn held_threads(
        &self,
        workspace: &str,
        identity: (u64, u64),
        deadline: Instant,
    ) -> Option<BTreeSet<Uuid>> {
        let parent = self.current(workspace, identity).ok()?;
        let home = codex_home(&parent).ok()?;
        let held = rollout::held_threads(parent.descriptors().ok()?, &home, deadline).ok()?;
        self.current(workspace, identity).ok()?;
        Some(held)
    }

    pub(crate) fn current(
        &self,
        workspace: &str,
        expected: (u64, u64),
    ) -> Result<Process, Refusal> {
        let parent = Process::new(&self.proc, self.parent.0);
        let shim = Process::new(&self.proc, self.shim.0);
        if parent.stat().ok() != Some(self.parent.1)
            || shim.stat().ok() != Some(self.shim.1)
            || parent.exe_identity().ok() != Some(self.executable)
            || !parent.codex_shared_parent().unwrap_or(false)
        {
            return Err(Refusal::UnknownProcess);
        }
        if shim.cwd_identity().ok() != Some(expected) {
            return Err(MISMATCH);
        }
        for root in [shim.root(), parent.root()] {
            check_directory(&root, workspace, expected)?;
        }
        Ok(parent)
    }
}

pub(crate) fn codex_home(process: &Process) -> Result<String, Refusal> {
    match process.environment("CODEX_HOME")? {
        Some(dir) => Ok(dir),
        None => Ok(format!("{}/.codex", super::process_home(process)?)),
    }
}

pub(crate) fn prove(parent: &Process, thread: Uuid, workspace: &str) -> Result<(), Refusal> {
    let root = parent.root();
    let check = || {
        let home = codex_home(parent).map_err(|_| rollout::Refusal::Unproven)?;
        let fds = parent
            .descriptors()
            .map_err(|_| rollout::Refusal::Unproven)?;
        rollout::prove(fds, &home, thread, workspace, |path| {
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

fn check_directory(root: &Path, workspace: &str, expected: (u64, u64)) -> Result<(), Refusal> {
    let dir = contained::open_dir(root, workspace).map_err(|_| MISMATCH)?;
    let meta = File::from(dir).metadata().map_err(|_| MISMATCH)?;
    ((meta.dev(), meta.ino()) == expected)
        .then_some(())
        .ok_or(MISMATCH)
}

#[cfg(test)]
mod pinned_codex;
