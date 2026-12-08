use super::{
    Endpoint, ProofRelay,
    process::{Process, Workspace, matches_peer, workspace},
    signing::{ClaudeImage, claude_hash, hardened_shim},
};
use checklist_cli_native_proof::macos::processes::{executable, process_record};
use checklist_cli_native_proof::macos::stdio::{Stdio, Transport};
use checklist_client::commands::BrokerBinding;
use std::path::PathBuf;
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
pub struct ClaudeLaunch {
    pub endpoint: Endpoint,
    pub workspace: Workspace,
    pub worker_executable: PathBuf,
    lineage: Vec<(Process, [u8; 20])>,
    stdio: Stdio,
}

impl ClaudeLaunch {
    pub fn worker_identity(&self) -> ((u64, u64), [u8; 20]) {
        let (worker, build) = self
            .lineage
            .first()
            .expect("Claude worker already observed");
        (worker.started, *build)
    }

    pub fn worker_pid_version(&self) -> u32 {
        self.lineage
            .first()
            .expect("Claude worker already observed")
            .0
            .version
    }

    pub fn desktop_cdhash(&self) -> [u8; 20] {
        self.lineage
            .last()
            .expect("Claude Desktop already observed")
            .1
    }

    /// The error names the failed step. It never carries a secret.
    pub fn observe(
        shim_pid: i32,
        credentials: (u32, u32),
        started: (u64, u64),
        audit_token: &[u32; 8],
    ) -> Result<Self, String> {
        let child = need(
            u32::try_from(shim_pid).ok().and_then(Process::read),
            "the shim process record",
        )?;
        if !matches_peer(audit_token, (shim_pid, credentials, started), child) {
            return Err("the shim does not match its connection audit token".into());
        }
        if !hardened_shim(shim_pid) {
            return Err("the shim is not the Hardened Runtime Checklist binary".into());
        }
        let worker = need(parent(child), "the direct parent Claude worker")?;
        let code_hash = need(
            claude_hash(worker.pid, ClaudeImage::Worker),
            "the Claude worker signature",
        )?;
        let lineage = need(
            lineage(worker, code_hash, parent, claude_hash),
            "the signed Claude Desktop lineage",
        )?;
        let stdio = Stdio::observe(child.pid, worker.pid, Transport::Socket)
            .map_err(|error| error.to_string())?;
        let cwd = need(workspace(child.pid), "the shim workspace")?;
        let started_at = need(
            worker
                .started
                .0
                .checked_mul(1_000_000)
                .and_then(|micros| micros.checked_add(worker.started.1)),
            "the Claude worker start time",
        )?;
        let endpoint = need(
            ProofRelay::observe_endpoint(worker.pid, worker.uid, started_at, &cwd.path),
            "the Claude session registry relay endpoint",
        )?;
        let executable = need(executable(worker.pid), "the Claude worker executable path")?;
        unchanged(&lineage, child, &cwd)?;
        Ok(Self {
            endpoint,
            workspace: cwd,
            worker_executable: executable,
            lineage,
            stdio,
        })
    }
}

fn need<T>(value: Option<T>, step: &str) -> Result<T, String> {
    value.ok_or_else(|| format!("{step} is unavailable or failed verification"))
}

/// The lineage, the shim and the worker workspace did not change during the proof.
fn unchanged(
    lineage: &[(Process, [u8; 20])],
    child: Process,
    cwd: &Workspace,
) -> Result<(), String> {
    if !lineage
        .iter()
        .all(|(process, _)| Process::read(process.pid) == Some(*process))
    {
        return Err("the Claude lineage changed during the proof".into());
    }
    if Process::read(child.pid) != Some(child) {
        return Err("the shim process changed during the proof".into());
    }
    if workspace(lineage[0].0.pid).as_ref() != Some(cwd) {
        return Err("the Claude worker workspace differs from the shim workspace".into());
    }
    Ok(())
}

// The separate desktop dispatch registration has no live shim evidence.
pub(in super::super) fn legacy_generation(installation: &str, peer: super::Peer) -> Option<Uuid> {
    let process = process_record(peer.pid)?;
    let started = (process.pbi_start_tvsec, process.pbi_start_tvusec);
    let micros = started.0.checked_mul(1_000_000)?.checked_add(started.1)?;
    if (process.pbi_uid, micros) != (peer.uid, peer.started_at) {
        return None;
    }
    let credentials = (peer.uid, process.pbi_gid);
    BrokerBinding::claude_desktop_worker_generation(
        installation,
        peer.pid,
        credentials,
        started,
        None,
    )
    .ok()
}

fn parent(child: Process) -> Option<Process> {
    Process::read(child.parent).filter(|parent| child.is_child_of(*parent))
}

fn lineage(
    worker: Process,
    worker_hash: [u8; 20],
    read_parent: impl Fn(Process) -> Option<Process>,
    signed: impl Fn(u32, ClaudeImage) -> Option<[u8; 20]>,
) -> Option<Vec<(Process, [u8; 20])>> {
    let mut observed = vec![(worker, worker_hash)];
    let mut child = worker;
    // Support the Desktop app and the signed intermediate helpers it uses.
    for _ in 0..4 {
        let parent = read_parent(child)?;
        if let Some(hash) = signed(parent.pid, ClaudeImage::Desktop) {
            observed.push((parent, hash));
            return Some(observed);
        }
        observed.push((parent, signed(parent.pid, ClaudeImage::Helper)?));
        child = parent;
    }
    None
}

#[cfg(test)]
mod tests;
