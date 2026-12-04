use super::launch::ObservedShim;
use crate::desktop_providers::claude::Endpoint;
use checklist_cli_host::shim::supervised::SignedProcess;
use checklist_client::commands::BrokerBinding;
use std::{io, path::PathBuf};
use uuid::Uuid;

pub(super) trait ProviderLaunchProof: Send + Sync {
    /// Bind the sole observed endpoint holder to one protected conversation.
    /// The provider must prove that only this shim can access its endpoint,
    /// including between inventories and across re-exec. Provider-controlled
    /// isolation must exclude inheritance and transfer to any other process.
    /// Refuse without this evidence or if it is no longer current.
    fn verify_isolated_launch(&self, shim: &ObservedShim) -> io::Result<VerifiedLaunch>;

    /// Protected native launchers supply a pinned delivery route when they
    /// require the conversation to return a server proof before admission.
    fn conversation_delivery(
        &self,
        _launch: &VerifiedLaunch,
    ) -> io::Result<Option<(Endpoint, String)>> {
        Ok(None)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct VerifiedLaunch {
    pub process: SignedProcess,
    pub provider: Provider,
    pub installation: Uuid,
    pub conversation: Uuid,
    pub workspace: PathBuf,
}

impl VerifiedLaunch {
    pub(super) fn canonical_conversation(&self) -> io::Result<Uuid> {
        if self.provider != Provider::Claude {
            return Ok(self.conversation);
        }
        let worker = &self.process;
        BrokerBinding::claude_desktop_worker_generation(
            &self.installation.to_string(),
            worker.pid.try_into().map_err(io::Error::other)?,
            (worker.uid, worker.gid),
            worker.started,
        )
        .map_err(io::Error::other)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Provider {
    Codex,
    Claude,
}

impl Provider {
    pub(super) fn binding(self) -> (&'static str, &'static str) {
        match self {
            Self::Codex => ("codex", "codex_desktop"),
            Self::Claude => ("claude", "claude_desktop"),
        }
    }
}

pub(super) struct Refuse;

impl ProviderLaunchProof for Refuse {
    fn verify_isolated_launch(&self, shim: &ObservedShim) -> io::Result<VerifiedLaunch> {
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
