//! MCP serving on an admitted channel.
//!
//! The shim front end runs on the provider's own stdio; the container broker runs on
//! the other end of a socket pair. An issuer without stored machine state stays in
//! diagnostics mode.

mod proof;
use proof::{claude, codex, register_live, required_thread};

use super::{Channel, diagnostics, workspace::Workspace};
use crate::{
    Refusal,
    admission::ProviderKind,
    broker::{self, Enrollment, Host},
    conversation,
    machine::{Issuers, MachineStore},
    procfs::Process,
    relay,
    staging::Stager,
};
use checklist_cli_container_relay::{
    ActiveSession, EnrollmentFailure, Registry, ReuseTarget, resume_or_enroll,
};
use checklist_cli_host::shim::{
    self,
    container::{run_diagnostics_on, run_on},
};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{
    BrokerBinding, Machine,
    mcp::channel::{BeforeDispatch, BrokerIo, BrokerReply, SourceCapture},
};
use serde_json::Value;
use std::{cell::Cell, collections::BTreeSet, io, path::Path, sync::Arc};
use tokio::{io::{AsyncBufRead, AsyncWrite, BufReader}, net::UnixStream, time::Instant};
use uuid::Uuid;

/// The directory that holds one machine state directory for each issuer.
pub const STATE_ROOT: &str = "/var/lib/checklist-container-host";

/// The machine state of each provisioned issuer, and the sessions of the live channels.
pub struct Stores(Arc<Issuers>, Registry);

impl Stores {
    /// Check `<root>/<issuer>/machine.json` of each issuer. An issuer without that file
    /// stays in diagnostics mode until its pairing writes it; no restart is needed. A
    /// file that is not private or does not parse is logged; the other issuers serve,
    /// and that issuer's connections refuse until the file is right.
    pub fn open<'a>(root: &Path, issuers: impl Iterator<Item = &'a str>) -> Self {
        let (stores, registry) = (Arc::new(Issuers::new(root)), Registry::default());
        let names: Vec<&str> = issuers.collect();
        relay::start(&stores, &names, &registry);
        let mut unpaired = Vec::new();
        for &issuer in &names {
            match stores.get(issuer) {
                Ok(store) => unpaired.extend(store.is_none().then_some(issuer)),
                Err(error) => eprintln!("checklist-container-host: issuer {issuer}: {error}"),
            }
        }
        if !unpaired.is_empty() {
            let names = unpaired.join(", ");
            eprintln!("checklist-container-host: issuers not paired yet: {names}");
        }
        Self(stores, registry)
    }

    /// Serve MCP on the channel until the provider or the broker closes it.
    pub fn serve(&self, channel: &Arc<Channel>) -> Result<(), Refusal> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let Some(workspace) = &channel.workspace else {
            channel.recheck()?;
            return runtime
                .block_on(run_diagnostics_on(
                    channel.requests.reader()?,
                    channel.replies.writer()?,
                ))
                .map_err(Refusal::from);
        };
        let store = match self.0.get(&channel.issuer) {
            Ok(Some(store)) => store,
            Ok(None) => return diagnostics(channel),
            Err(error) => {
                eprintln!(
                    "checklist-container-host: issuer {}: {error}",
                    channel.issuer
                );
                return Err(Refusal::Unavailable);
            }
        };
        runtime
            .block_on(serve(channel, workspace, &store, &self.1))
            .map_err(Refusal::from)
    }
}

async fn serve(
    channel: &Arc<Channel>,
    workspace: &Workspace,
    store: &Arc<MachineStore>,
    registry: &Registry,
) -> io::Result<()> {
    let input = channel.requests.reader()?;
    let output = channel.replies.writer()?;
    let (front, back) = UnixStream::pair()?;
    let shim =
        shim::Channel::from_container_stream(front, store.origin(), workspace.shared.is_some());
    let front_end = run_on(shim, shim::DEFAULT_TIMEOUT, input, output);
    let (reader, mut writer) = back.into_split();
    let mut reader = BufReader::new(reader);
    let mut host = Sessions {
        channel,
        workspace,
        store,
        registry,
        pinned_claude: Cell::new(None),
    };
    let back_end = broker::serve(&mut host, store.origin(), &mut reader, &mut writer);
    tokio::select! {
        _front = front_end => _front,
        _back = back_end => _back,
    }
}

struct Sessions<'a> {
    channel: &'a Arc<Channel>,
    workspace: &'a Workspace,
    store: &'a Arc<MachineStore>,
    registry: &'a Registry,
    pinned_claude: Cell<Option<Uuid>>,
}

impl Host for Sessions<'_> {
    /// The registration drops with the session, when the channel ends or revokes it.
    type Session = ActiveSession;

    fn conversation(&self, request: &Value) -> Result<Uuid, Refusal> {
        if self.channel.read_only {
            return Ok(super::read_only::conversation_id(
                &self.channel.container.name,
                &self.workspace.path,
            ));
        }
        if let Some(shared) = &self.workspace.shared {
            let thread = required_thread(request)?;
            shared.check(thread, &self.workspace.path, self.workspace.identity)?;
            return Ok(thread);
        }
        let process = Process::new(&self.channel.proc, self.channel.parent.0);
        match self.channel.provider {
            ProviderKind::Claude => {
                let id = claude(&process, request, self.pinned_claude.get())?;
                self.pinned_claude.set(Some(id));
                Ok(id)
            }
            ProviderKind::Codex => codex(&process, request),
            ProviderKind::Gemini => conversation::gemini::prove(&process),
        }
    }

    fn recheck(&self) -> Result<(), Refusal> {
        self.channel.recheck()
    }

    fn discovery_current(&self) -> bool {
        self.workspace.shared.as_ref().is_none_or(|shared| {
            self.channel.recheck().is_ok()
                && shared.current(&self.workspace.path, self.workspace.identity).is_ok()
        })
    }

    fn stored_catalog(&self) -> Vec<Value> {
        self.store.catalogs.get(&self.workspace.path)
    }

    fn git_capture_available(&self) -> bool {
        !self.channel.read_only && Stager::host_can_capture()
    }

    fn read_only(&self) -> bool {
        self.channel.read_only
    }

    fn held_conversations(&self, deadline: Instant) -> Option<BTreeSet<Uuid>> {
        self.workspace.shared.as_ref()?.held_threads(
            &self.workspace.path,
            self.workspace.identity,
            deadline.into_std(),
        )
    }

    fn can_release_checkout(&self, session: &mut Self::Session) -> bool {
        session.parts().is_some_and(|(_, _, session)| session.can_release_checkout())
    }

    async fn enroll(
        &mut self,
        conversation: Uuid,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        (id, deadline): (&Value, Instant),
    ) -> io::Result<Enrollment<Self::Session>> {
        let scope = self.channel.provider.container_scope();
        let Some(binding) = self
            .store
            .binding(&self.workspace.path, scope, conversation)
        else {
            return Ok(BeforeDispatch::Finished(Err(Box::new("workspace_binding"))));
        };
        // Let the host finish issuer credential rotation before observing call cancellation.
        let machine = self.store.machine().await?;
        let pending = async {
            self.enroll_agent(machine, &binding, conversation)
                .await
                .map_err(|failure| Box::new(failure) as Box<dyn std::fmt::Display>)
        };
        if self.workspace.shared.is_some() {
            io.before_dispatch(id, deadline, pending).await
        } else {
            Ok(BeforeDispatch::Finished(pending.await))
        }
    }

    async fn exchange(
        &mut self,
        active: &mut Self::Session,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let Some((thread, machine, session)) = active.parts() else {
            return Ok(None);
        };
        let verify = async |reenroll| self.current(thread, reenroll);
        let name = request["params"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let reply = session
            .exchange(machine, io, verify, request, deadline)
            .await?;
        if let (Some(recipient), Some((value, _))) =
            (NativeRecipient::enrolled(&session.enrolled), &reply)
        {
            self.registry
                .observe_pickup(recipient.session, recipient.generation, &name, value);
        }
        Ok(reply)
    }

    fn revoke(&mut self, session: &mut Self::Session) {
        session.revoke();
    }
}

impl Sessions<'_> {
    async fn enroll_agent(
        &self,
        machine: Machine,
        binding: &BrokerBinding,
        conversation: Uuid,
    ) -> Result<(ActiveSession, Vec<Value>), EnrollmentFailure> {
        let scope = if self.channel.read_only {
            format!("{}:ro", self.channel.provider.container_scope())
        } else {
            self.channel.provider.container_scope().to_owned()
        };
        let key = (self.workspace.path.clone(), scope, conversation);
        let verify = async |reenroll| self.current(conversation, reenroll);
        let make_source = || {
            (!self.channel.read_only)
                .then(|| stager(self.channel, self.workspace, self.store, conversation))
                .flatten()
        };
        let target = ReuseTarget {
            sessions: Arc::clone(&self.store.sessions),
            catalogs: &self.store.catalogs,
            key,
        };
        resume_or_enroll(
            target,
            machine,
            binding,
            verify,
            make_source,
            |session| register_live(self.channel, self.registry, session),
        )
        .await
    }

    /// Recheck the same thread and root before each server request and dispatch.
    fn current(&self, thread: Uuid, reenroll: bool) -> io::Result<Option<Value>> {
        if reenroll {
            return Err(io::Error::other("container conversation must enroll again"));
        }
        self.channel
            .recheck()
            .map_err(|refusal| io::Error::other(refusal.code()))?;
        if let Some(shared) = &self.workspace.shared {
            shared
                .check(thread, &self.workspace.path, self.workspace.identity)
                .map_err(|refusal| io::Error::other(refusal.code()))?;
        }
        Ok(None)
    }
}

/// The file stager for `attachment_add` and `project_icon_import` with a `path`. Without
/// it (the provider ended or runs as root) such a call returns `FILE_ACCESS_REQUIRED`.
fn stager(
    channel: &Arc<Channel>,
    workspace: &Workspace,
    store: &Arc<MachineStore>,
    thread: Uuid,
) -> Option<Arc<dyn SourceCapture>> {
    let container = channel.container.name.as_str();
    let stager = Stager::new(
        channel.proc.clone(),
        channel.parent,
        container,
        (&workspace.path, workspace.identity),
        channel.user,
        Arc::clone(store),
    );
    match stager {
        Ok(stager) => Some(Arc::new(stager.with_channel(
            channel,
            workspace.shared.clone(),
            thread,
        ))),
        Err(error) => {
            eprintln!("checklist-container-host: no file staging: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests;
