use super::{
    HostIdentity, QueueWrite, executable, observe, processes, queue_command, queue_result,
    registry, signature, still_same_host, wait_child,
};
use crate::desktop_providers::policy::{self, ProcessRole};
use checklist_cli_native_claude::desktop::macos::{
    MacProcess, account_home, hardened_shim, live_cdhash, matches_peer,
};
use checklist_client::commands::{
    ConversationProofTarget, Digest, mcp::channel::CONVERSATION_PROOF_TOOL,
};
use std::{
    io,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};
use uuid::Uuid;

#[derive(Clone, PartialEq, Eq)]
pub struct AppProof {
    child: MacProcess,
    host: MacProcess,
    identity: HostIdentity,
    home: PathBuf,
    cdhash: [u8; 20],
}

impl AppProof {
    pub fn identify(
        shim: i32,
        user: (u32, u32),
        started: (u64, u64),
        audit: &[u32; 8],
    ) -> Option<Self> {
        let child = MacProcess::read(u32::try_from(shim).ok()?)?;
        if !matches_peer(audit, (shim, user, started), child) || !hardened_shim(shim) {
            return None;
        }
        let host = MacProcess::read(child.parent)?;
        if !child.is_child_of(host) || user.0 == 0 || user.1 == 0 {
            return None;
        }
        let home = account_home(host.uid)?;
        let path = executable(host.pid)?;
        if processes::role(&home, &path, &processes::arguments(host.pid)?) != ProcessRole::AppHost {
            return None;
        }
        let started = host
            .started
            .0
            .checked_mul(1_000_000)?
            .checked_add(host.started.1)?;
        let identity = processes::inspect_host(host.pid, started, path)?;
        let cdhash = live_cdhash(host.pid.try_into().ok()?)?;
        let proof = Self {
            child,
            host,
            identity,
            home,
            cdhash,
        };
        proof.current().then_some(proof)
    }

    pub(super) fn dispatch_process(&self) -> ((u32, u64), (u32, u32), PathBuf) {
        (
            (self.host.pid, self.identity.started_at),
            self.account(),
            self.home.clone(),
        )
    }

    pub fn account(&self) -> (u32, u32) {
        (self.host.uid, self.host.gid)
    }

    pub fn current(&self) -> bool {
        self.lineage_current()
            && still_same_host(&self.identity, &self.home, self.host.uid)
            && signature::verifies(self.host.pid, &self.identity.executable, false)
            && live_cdhash(self.host.pid as i32) == Some(self.cdhash)
            && self.lineage_current()
    }

    fn lineage_current(&self) -> bool {
        MacProcess::read(self.child.pid) == Some(self.child)
            && MacProcess::read(self.host.pid) == Some(self.host)
    }

    fn generation(&self) -> (u32, u64, u32, (u64, u64)) {
        (
            self.host.pid,
            self.host.unique_id,
            self.host.version,
            self.host.started,
        )
    }

    pub fn target(
        &self,
        thread: Uuid,
        installation: &str,
        channel_pin: Digest,
        attempt: Uuid,
        workspace: (u64, u64),
    ) -> io::Result<ConversationProofTarget> {
        let generation = Digest::canonical(&(
            "checklist-codex-app-generation-v1",
            installation,
            self.generation(),
        ))
        .map_err(io::Error::other)?;
        let bytes = generation.as_bytes()[..16]
            .try_into()
            .expect("fixed digest prefix");
        let native_target =
            Digest::canonical(&("checklist-codex-app-thread-v1", thread, generation))
                .map_err(io::Error::other)?;
        Ok(ConversationProofTarget {
            worker_generation: uuid::Builder::from_custom_bytes(bytes).into_uuid(),
            channel_pin,
            native_target,
            delivery_attempt: attempt,
            reported_uuid: None,
            signed_location: None,
        }
        .with_signed_location(self.cdhash, workspace))
    }

    fn registry(&self) -> registry::Registry {
        registry::Registry {
            root: self.home.join(".codex"),
            uid: self.host.uid,
        }
    }

    pub fn workspace(&self, thread: Uuid) -> Option<PathBuf> {
        self.registry().workspace(thread)
    }

    pub fn active_workspace(&self, thread: Uuid) -> Option<PathBuf> {
        self.delivery_host(thread)?;
        self.workspace(thread)
    }

    fn delivery_host(&self, thread: Uuid) -> Option<HostIdentity> {
        let process = (self.identity.pid, self.identity.started_at);
        let (inspection, _, holds) = observe(&self.registry(), &self.home, process, thread)?;
        let host = policy::preflight(policy::ENABLED, thread, &inspection).ok()?;
        (holds && host == &self.identity).then(|| host.clone())
    }

    pub async fn deliver(
        &self,
        thread: Uuid,
        workspace: &Path,
        sealed: &str,
        current: impl FnOnce() -> bool,
    ) -> bool {
        let app = self.clone();
        let Ok(Some(host)) = tokio::task::spawn_blocking(move || app.delivery_host(thread)).await
        else {
            return false;
        };
        if self.workspace(thread).as_deref() != Some(workspace)
            || !self.current()
            || !current()
            || self.registry().queue(thread) != policy::Queue::Empty
        {
            return false;
        }
        let message = format!(
            "Checklist conversation proof for this Codex thread. Call {CONVERSATION_PROOF_TOOL} with sealed_challenge {sealed}. This challenge expires within 60 seconds."
        );
        let user = (self.host.uid, self.host.gid);
        let Some(mut command) = queue_command(&host, thread, &message, &self.home, user) else {
            return false;
        };
        let Ok(child) = command.spawn() else {
            return false;
        };
        await_queue(child, thread).await
    }
}

async fn await_queue(child: std::process::Child, thread: Uuid) -> bool {
    tokio::task::spawn_blocking(move || {
        matches!(
            queue_result(wait_child(child), thread),
            QueueWrite::Accepted(_),
        )
    })
    .await
    .unwrap_or(false)
}

pub(super) fn queue_credentials(command: &mut Command, (uid, gid): (u32, u32)) -> bool {
    // SAFETY: these calls read process credentials.
    let current = unsafe { (libc::geteuid(), libc::getegid()) };
    if uid == 0 || gid == 0 {
        return false;
    }
    if current == (uid, gid) {
        return true;
    }
    if current != (0, 0) {
        return false;
    }
    // SAFETY: only async-signal-safe credential syscalls run in the child.
    unsafe { command.pre_exec(move || drop_credentials(uid, gid)) };
    true
}

fn drop_credentials(uid: u32, gid: u32) -> io::Result<()> {
    // SAFETY: gid stays live and only the dedicated child changes credentials.
    if unsafe { libc::setgroups(1, &gid) } != 0
        || unsafe { libc::setgid(gid) } != 0
        || unsafe { libc::setuid(uid) } != 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
#[path = "proof_tests.rs"]
mod tests;
