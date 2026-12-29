use super::{provider::VerifiedLaunch, wake::Hints};
use crate::desktop_providers::{Provider, Target};
use checklist_cli_host::mac_machine::{MacStore, ObservedWorkspace};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::BrokerBinding;
use std::{io, ops::Deref, sync::Arc};

pub(super) use checklist_cli_host::mac_machine::{CodexExec, DIRECTORY, Workload};

pub(super) struct Store {
    machine: Arc<MacStore>,
    pub(super) hints: Hints,
}

impl Deref for Store {
    type Target = MacStore;

    fn deref(&self) -> &MacStore {
        &self.machine
    }
}

impl Store {
    pub(super) fn open(origin: &str, initialize: bool) -> io::Result<Self> {
        Ok(Self {
            machine: Arc::new(MacStore::open(origin, initialize)?),
            hints: Hints::default(),
        })
    }

    pub(super) fn mac_store(&self) -> Arc<MacStore> {
        Arc::clone(&self.machine)
    }

    pub(super) fn grant(&self, launch: &VerifiedLaunch) -> io::Result<BrokerBinding> {
        self.machine.grant(ObservedWorkspace {
            owner: (launch.process.uid, launch.process.gid),
            provider: launch.provider,
            installation: launch.installation,
            path: &launch.workspace,
            conversation: launch.canonical_conversation()?,
        })
    }

    pub(super) fn wake_target(
        &self,
        binding: &BrokerBinding,
        recipient: NativeRecipient,
    ) -> Option<Target> {
        let provider = match binding.binding_scope.as_str() {
            "claude_desktop" => Provider::Claude,
            "codex_desktop" => Provider::Codex,
            _ => return None,
        };
        if recipient.session.is_nil() || recipient.generation <= 0 {
            return None;
        }
        Some(Target {
            project_id: self.machine.wake_project().ok()??,
            session_id: recipient.session.to_string(),
            recipient_generation: recipient.generation,
            installation: binding.native_installation.clone(),
            conversation: binding.conversation.parse().ok()?,
            provider,
        })
    }
}
