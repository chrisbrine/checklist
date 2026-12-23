//! MCP serving on an admitted channel.
//!
//! The shim front end runs on the provider's own stdio; the container broker runs on
//! the other end of a socket pair, which the front end replaces after a lost exchange
//! (see `recovery`). An issuer without stored machine state stays in diagnostics mode.

mod enrollment;
mod folder;
mod proof;
mod recovery;
use proof::{claude, codex, required_thread};

use super::{
    Channel, diagnostics,
    workspace::{Cwd, Workspace},
};
use crate::{
    Refusal,
    admission::ProviderKind,
    broker::{Enrollment, Host},
    conversation,
    machine::{Issuers, MachineStore},
    procfs::Process,
    relay,
    staging::Stager,
};
use checklist_cli_container_relay::{
    ActiveSession, ConversationTarget, RECHECK_BOUND, Registry, Supervisor, Tools, unavailable,
};
use checklist_cli_host::shim::{
    self,
    container::{run_diagnostics_on, serve_channel},
};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::mcp::{
    channel::{BeforeDispatch, BrokerIo, BrokerReply},
    listing::DeclaredSnapshot,
};
use serde_json::Value;
use std::{cell::Cell, collections::BTreeSet, io, path::Path, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncRead, AsyncWrite},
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
            return Ok(runtime.block_on(diagnostics)?);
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
        let outcome = runtime
            .block_on(serve(channel, workspace, &store, self))
            .map_err(|error| unavailable(format_args!("channel ended: {error}")));
        runtime.shutdown_timeout(Duration::from_millis(100));
        outcome
    }
}

async fn serve(
    channel: &Arc<Channel>,
    workspace: &Workspace,
    store: &Arc<MachineStore>,
    stores: &Stores,
) -> io::Result<()> {
    let (input, output) = (channel.requests.reader()?, channel.replies.writer()?);
    let probe = Arc::clone(channel);
    let mut host = Sessions {
        channel,
        workspace,
        store,
        issuers: &stores.0,
        registry: &stores.1,
        supervisor: Supervisor::new(move || probe.recheck(), RECHECK_BOUND, true),
        pinned_claude: Cell::new(None),
        host_can_capture: Stager::host_can_capture,
        read_cwd: Cwd::read,
    };
    let shared = workspace.shared.is_some();
    let result = serve_until_left(&mut host, (store.origin(), shared), input, output).await;
    if let Some(key) = channel.channel_key() {
        store.declared.remove(&key);
    }
    result
}

/// Serve the channel until it ends. A client may leave while the host still writes a reply, for
/// example a command that its caller stopped. That is an end and no refusal (CL-830). Every other
/// error, and an end after a recheck latched a refusal, stays an error.
async fn serve_until_left(
    host: &mut impl Host,
    route: (&str, bool),
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    match serve_io(host, route, input, output).await {
        Err(error) if client_left(&error, host.recovers()) => {
            eprintln!("checklist-container-host: channel ended: its client left ({error})");
            Ok(())
        }
        result => result,
    }
}

/// `recovers` is false once a recheck refused the channel (`Host::recovers`).
fn client_left(error: &io::Error, recovers: bool) -> bool {
    use io::ErrorKind::{BrokenPipe, ConnectionReset};
    recovers && matches!(error.kind(), BrokenPipe | ConnectionReset)
}

/// Run the shim front end on the provider's stdio and the broker on `host`.
async fn serve_io(
    host: &mut impl Host,
    (origin, shared_codex): (&str, bool),
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let serve = async |connection| recovery::serve_once(host, origin, connection).await;
    serve_channel((origin, shared_codex), shim::DEFAULT_TIMEOUT, (input, output), serve).await
}

struct Sessions<'a> {
    channel: &'a Arc<Channel>,
    workspace: &'a Workspace,
    store: &'a Arc<MachineStore>,
    issuers: &'a Issuers,
    registry: &'a Registry,
    supervisor: Supervisor,
    pinned_claude: Cell<Option<Uuid>>,
    /// `Stager::host_can_capture`: the host can run Git capture.
    host_can_capture: fn() -> bool,
    /// `Cwd::read`: the provider's cwd from the kernel's `/proc/<pid>/cwd` link.
    read_cwd: fn(&Process) -> Result<Cwd, Refusal>,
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

    async fn recheck(&self) -> Result<(), Refusal> { self.supervisor.check().await }

    /// Only a refusal of the channel latches; `HOST_UNAVAILABLE` never does (CL-742).
    fn recovers(&self) -> bool {
        let state = self.supervisor.is_verified_nonblocking();
        !matches!(state, Err(refusal) if refusal != Refusal::Unavailable)
    }

    async fn prepare_discovery(&self) {
        if self.workspace.shared.is_some() { let _ = self.supervisor.check().await; }
    }

    fn discovery_current(&self) -> bool {
        let Some(shared) = &self.workspace.shared else { return true };
        let Err(refusal) = self.supervisor.is_verified_nonblocking().and_then(|()| shared.current()) else {
            return true;
        };
        eprintln!("checklist-container-host: discovery_current failed: {}", refusal.code());
        false
    }

    fn declared_catalog(&self) -> (DeclaredSnapshot, bool) {
        let snapshot = self.channel.channel_key().map_or_else(DeclaredSnapshot::default, |k| self.store.declared.get(&k));
        (snapshot, self.channel.reconnected)
    }

    fn remember_declared(&self, snapshot: DeclaredSnapshot) {
        if let Some(key) = self.channel.channel_key() { self.store.declared.remember(&key, snapshot); }
    }

    /// A bindable folder lists its own stored catalog, else the approved workspace's.
    fn stored_catalog(&self) -> Tools {
        let own = self.dynamic_folder_path().map(|path| self.store.catalogs.get(&path));
        let schemas = own.filter(|s| !s.is_empty()).unwrap_or_else(|| self.store.catalogs.get(&self.workspace.path));
        self.with_folder_tool(schemas)
    }

    /// CL-677: a bindable folder offers Git capture before its first call enrolls it.
    fn git_capture_available(&self) -> bool {
        !self.channel.read_only
            && (self.workspace.git_capture_allowed() || self.dynamic_folder_path().is_some())
            && (self.host_can_capture)()
    }

    fn read_only(&self) -> bool { self.channel.read_only }

    fn held_conversations(&self, deadline: Instant) -> Option<BTreeSet<Uuid>> {
        self.workspace.shared.as_ref()?.held_threads(deadline.into_std())
    }

    fn can_release_checkout(&self, session: &mut Self::Session) -> bool {
        session.parts().is_some_and(|(_, _, session)| session.can_release_checkout())
    }

    async fn enroll(
        &mut self, conversation: &ConversationTarget,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        (id, deadline): (&Value, Instant),
    ) -> io::Result<Enrollment<Self::Session>> {
        let machine = self.store.machine().await?;
        let pending = self.enroll_target(machine, conversation);
        if self.workspace.shared.is_some() { io.before_dispatch(id, deadline, pending).await } else { Ok(BeforeDispatch::Finished(pending.await)) }
    }

    async fn exchange(
        &mut self, active: &mut Self::Session,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value, deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let Some((thread, machine, session)) = active.parts() else { return Ok(None) };
        if request["params"]["name"] == checklist_cli_container_relay::workspace_bind::TOOL {
            return self.bind_folder(thread, &session.enrolled, io, request, deadline).await;
        }
        let verify = async |reenroll| self.current(thread, reenroll).await;
        let name = request["params"]["name"].as_str().unwrap_or_default().to_owned();
        let reply = session.exchange(machine, io, verify, request, deadline).await?;
        if let (Some(recipient), Some((value, _))) = (NativeRecipient::enrolled(&session.enrolled), &reply) {
            self.registry.observe_pickup(recipient.session, recipient.generation, &name, value);
        }
        Ok(reply)
    }

    fn revoke(&mut self, session: &mut Self::Session) { session.revoke(); }
}

impl Sessions<'_> {
    fn prove_claude(&self, process: &Process, request: &Value) -> Result<ConversationTarget, Refusal> {
        let target = claude(process, request, self.pinned_claude.get())?;
        if target.subagent.is_none() { self.pinned_claude.set(Some(target.conversation)); }
        Ok(target)
    }

    /// One supervisor check, and one fresh recheck after an operating error that did not
    /// latch, so one slow scan does not revoke an enrolled conversation (CL-742).
    async fn verified(&self) -> Result<(), Refusal> {
        match self.supervisor.check().await {
            Err(Refusal::Unavailable) if self.recovers() => self.supervisor.check().await,
            outcome => outcome,
        }
    }

    /// Recheck the same thread and root before each server request and dispatch.
    async fn current(&self, thread: Uuid, reenroll: bool) -> io::Result<Option<Value>> {
        if reenroll { return Err(io::Error::other("container conversation must enroll again")); }
        let check = match (self.verified().await, self.workspace.shared.clone()) {
            (Ok(()), Some(shared)) => tokio::task::spawn_blocking(move || shared.check(thread)).await.unwrap_or_else(|error| Err(unavailable(error))),
            (outcome, _) => outcome,
        };
        check.map(|()| None).map_err(|refusal| {
            let code = refusal.code();
            eprintln!("checklist-container-host: native proof failed thread={thread} reason={code}");
            io::Error::other(code)
        })
    }
}

#[cfg(test)]
mod tests;
