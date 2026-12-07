use super::{launch::ObservedShim, provision::Store};
use crate::desktop_providers::claude::macos::ClaudeLaunch;
use checklist_cli_host::shim::supervised::SignedProcess;
use checklist_client::commands::BrokerBinding;
use std::{io, path::PathBuf};
use uuid::Uuid;

pub(super) trait ProviderLaunchProof: Send + Sync {
    /// Resolve the currently observed shim to an exact native candidate.
    fn verify_launch(&self, shim: &ObservedShim) -> io::Result<VerifiedLaunch>;
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct VerifiedLaunch {
    pub process: SignedProcess,
    pub provider: Provider,
    pub installation: Uuid,
    pub conversation: Uuid,
    pub workspace: PathBuf,
    pub app: Option<ClaudeLaunch>,
    pub worker_pid_version: Option<u32>,
}

impl VerifiedLaunch {
    pub(super) fn canonical_conversation(&self) -> io::Result<Uuid> {
        if self.provider != Provider::Claude {
            return Ok(self.conversation);
        }
        let worker = &self.process;
        let version = self
            .worker_pid_version
            .ok_or_else(|| io::Error::other("Mac Claude worker generation is unavailable"))?;
        BrokerBinding::claude_desktop_worker_generation(
            &self.installation.to_string(),
            worker.pid.try_into().map_err(io::Error::other)?,
            (worker.uid, worker.gid),
            worker.started,
            Some(version),
        )
        .map_err(io::Error::other)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Provider {
    Codex,
    CodexCli,
    Claude,
}

impl Provider {
    pub(super) fn binding(self) -> (&'static str, &'static str) {
        match self {
            Self::Codex => ("codex", "codex_desktop"),
            Self::CodexCli => ("codex", "codex_cli"),
            Self::Claude => ("claude", "claude_desktop"),
        }
    }
}

pub(super) struct Refuse;

pub(super) struct Desktop<'a>(pub(super) &'a Store);

impl ProviderLaunchProof for Desktop<'_> {
    fn verify_launch(&self, shim: &ObservedShim) -> io::Result<VerifiedLaunch> {
        let shim_process = &shim.process;
        let Some(app) = ClaudeLaunch::observe(
            shim_process.pid,
            (shim_process.uid, shim_process.gid),
            shim_process.started,
            &shim.audit_token,
        ) else {
            return Refuse.verify_launch(shim);
        };
        let peer = app.endpoint.peer;
        let (started, code_hash) = app.worker_identity();
        let process = SignedProcess {
            pid: peer.pid.try_into().map_err(io::Error::other)?,
            uid: peer.uid,
            gid: shim.process.gid,
            started,
            executable: app.worker_executable.clone(),
            code_hash,
        };
        let installation = self.0.desktop_installation(
            Provider::Claude,
            (process.uid, process.gid),
            &app.workspace.path,
        )?;
        Ok(VerifiedLaunch {
            process,
            provider: Provider::Claude,
            installation,
            conversation: app.endpoint.conversation,
            workspace: app.workspace.path.clone(),
            worker_pid_version: Some(app.worker_pid_version()),
            app: Some(app),
        })
    }
}

impl ProviderLaunchProof for Refuse {
    fn verify_launch(&self, shim: &ObservedShim) -> io::Result<VerifiedLaunch> {
        // This inspection grants no authority. Even a recognized native worker
        // still needs the same-channel challenge and qualified descriptor path.
        let process = &shim.process;
        Err(io::Error::other(
            crate::desktop_providers::claude::macos::launch_refusal(
                process.pid,
                process.uid,
                process.gid,
                process.started,
                &process.executable,
            ),
        ))
    }
}
