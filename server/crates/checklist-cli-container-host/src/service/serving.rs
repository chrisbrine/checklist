//! MCP serving on an admitted channel.
//!
//! The shim front end runs on the provider's own stdio; the container broker runs on
//! the other end of a socket pair. An issuer without stored machine state stays in
//! diagnostics mode.

mod enrollment;
mod folder;
mod proof;
use proof::{claude, codex, required_thread};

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
use checklist_cli_container_relay::folder_route_changed as route_changed;
use checklist_cli_container_relay::{ActiveSession, ConversationTarget, Registry};
use checklist_cli_host::shim::{
    self,
    container::{run_diagnostics_on, run_on},
};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::mcp::channel::{BeforeDispatch, BrokerIo, BrokerReply};
use serde_json::Value;
use std::{cell::Cell, collections::BTreeSet, io, path::Path, sync::Arc};
use tokio::{
    io::{AsyncBufRead, AsyncWrite, BufReader},
    net::UnixStream,
    time::Instant,
};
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
            let diagnostics =
                run_diagnostics_on(channel.requests.reader()?, channel.replies.writer()?);
            return runtime.block_on(diagnostics).map_err(Refusal::from);
        };
        let issuer = &channel.issuer;
        let store = match self.0.get(issuer) {
            Ok(Some(store)) => store,
            Ok(None) => return diagnostics(channel),
            Err(error) => {
                eprintln!("checklist-container-host: issuer {issuer}: {error}");
                return Err(Refusal::Unavailable);
            }
        };
        runtime
            .block_on(serve(channel, workspace, &store, self))
            .map_err(Refusal::from)
    }
}

async fn serve(
    channel: &Arc<Channel>,
    workspace: &Workspace,
    store: &Arc<MachineStore>,
    stores: &Stores,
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
        issuers: &stores.0,
        registry: &stores.1,
        pinned_claude: Cell::new(None),
        dynamic_folder: Cell::new(false),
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
    issuers: &'a Issuers,
    registry: &'a Registry,
    pinned_claude: Cell<Option<Uuid>>,
    dynamic_folder: Cell<bool>,
}

impl Host for Sessions<'_> {
    /// The registration drops with the session, when the channel ends or revokes it.
    type Session = ActiveSession;

    fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        if self.channel.read_only {
            return Ok(ConversationTarget::root(super::read_only::conversation_id(
                &self.channel.container.name,
                &self.workspace.path,
            )));
        }
        if let Some(shared) = &self.workspace.shared {
            let thread = required_thread(request)?;
            shared.check(thread)?;
            return Ok(ConversationTarget::root(thread));
        }
        let process = Process::new(&self.channel.proc, self.channel.parent.0);
        match self.channel.provider {
            ProviderKind::Claude => self.prove_claude(&process, request),
            ProviderKind::Codex => codex(&process, request).map(ConversationTarget::root),
            ProviderKind::Gemini => conversation::gemini::prove(&process, request),
        }
    }

    fn recheck(&self) -> Result<(), Refusal> {
        self.channel.recheck()?;
        let seen = || self.observed_folder().is_ok();
        let stale = route_changed(self.dynamic_folder.get(), self.workspace.repo_bound, seen);
        (!stale).then_some(()).ok_or(Refusal::FolderRouteChanged)
    }

    fn discovery_current(&self) -> bool {
        let Some(shared) = &self.workspace.shared else {
            return true;
        };
        let Err(refusal) = self.recheck().and_then(|()| shared.current()) else {
            return true;
        };
        let code = refusal.code();
        eprintln!("checklist-container-host: discovery_current failed: {code}");
        false
    }

    fn stored_catalog(&self) -> Vec<Value> {
        let mut schemas = self.store.catalogs.get(&self.workspace.path);
        self.add_folder_tool(&mut schemas);
        schemas
    }

    fn git_capture_available(&self) -> bool {
        !self.channel.read_only
            && (self.workspace.git_capture_allowed() || self.dynamic_folder.get())
            && Stager::host_can_capture()
    }

    fn read_only(&self) -> bool {
        self.channel.read_only
    }

    fn held_conversations(&self, deadline: Instant) -> Option<BTreeSet<Uuid>> {
        self.workspace
            .shared
            .as_ref()?
            .held_threads(deadline.into_std())
    }

    fn can_release_checkout(&self, session: &mut Self::Session) -> bool {
        session
            .parts()
            .is_some_and(|(_, _, session)| session.can_release_checkout())
    }

    async fn enroll(
        &mut self,
        conversation: &ConversationTarget,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        (id, deadline): (&Value, Instant),
    ) -> io::Result<Enrollment<Self::Session>> {
        // Finish issuer credential rotation before observing call cancellation.
        let machine = self.store.machine().await?;
        let pending = self.enroll_target(machine, conversation);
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
        if request["params"]["name"] == checklist_cli_container_relay::workspace_bind::TOOL {
            return self
                .bind_folder(thread, &session.enrolled, io, request, deadline)
                .await;
        }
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
    fn prove_claude(
        &self,
        process: &Process,
        request: &Value,
    ) -> Result<ConversationTarget, Refusal> {
        let target = claude(process, request, self.pinned_claude.get())?;
        if target.subagent.is_none() {
            self.pinned_claude.set(Some(target.conversation));
        }
        Ok(target)
    }

    /// Recheck the same thread and root before each server request and dispatch.
    fn current(&self, thread: Uuid, reenroll: bool) -> io::Result<Option<Value>> {
        if reenroll {
            return Err(io::Error::other("container conversation must enroll again"));
        }
        let shared = self.workspace.shared.as_ref();
        let check_thread = |()| shared.map_or(Ok(()), |s| s.check(thread));
        let check = self.recheck().and_then(check_thread);
        check.map(|()| None).map_err(|refusal| {
            let code = refusal.code();
            eprintln!(
                "checklist-container-host: native proof failed thread={thread} reason={code}"
            );
            io::Error::other(code)
        })
    }
}

#[cfg(test)]
mod tests;
