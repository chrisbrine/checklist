//! MCP serving on an admitted channel.
//!
//! The shim front end runs on the provider's own stdio; the container broker runs on
//! the other end of a socket pair, which the front end replaces after a lost exchange
//! (see `recovery`). An issuer without stored machine state stays in diagnostics mode.

mod enrollment;
mod folder;
mod proof;
mod recovery;
use proof::ClaudeCalls;

use super::{
    Channel, diagnostics,
    workspace::{Cwd, Workspace},
};
use crate::{
    Refusal,
    broker::{Enrollment, Host},
    journal::log,
    machine::{Issuers, MachineStore},
    procfs::Process,
    relay,
    staging::Stager,
};
use checklist_cli_container_relay::{
    ActiveSession, ConversationTarget, RECHECK_BOUND, Registry, Supervisor, Tools, unavailable,
};
use checklist_cli_host::shim::{
    self, CallRefused,
    container::{run_diagnostics_on, serve_channel},
};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::mcp::{
    channel::{BeforeDispatch, BrokerIo, BrokerReply},
    listing::DeclaredSnapshot,
};
use serde_json::Value;
use std::{collections::BTreeSet, io, path::Path, sync::Arc, time::Duration};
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
    pub fn open<'a>(root: &Path, issuers: impl Iterator<Item = &'a str>, uid: u32) -> Self {
        let (stores, registry) = (Arc::new(Issuers::new(root)), Registry::default());
        let names: Vec<&str> = issuers.collect();
        relay::start(&stores, &names, &registry, uid);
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

    /// Clone of the live channel registry shared with sibling broker listeners.
    pub fn registry(&self) -> Registry { self.1.clone() }

    /// Serve MCP on the channel until the provider or the broker closes it.
    pub fn serve(&self, channel: &Arc<Channel>) -> Result<(), Refusal> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let Some(workspace) = &channel.workspace else {
            channel.recheck()?;
            let (input, output) = (channel.requests.reader()?, channel.replies.writer()?);
            return refuse_end(runtime.block_on(serve_diagnostics(input, output)));
        };
        let issuer = &channel.issuer;
        let store = match self.0.get(issuer) {
            Ok(Some(store)) => store,
            Ok(None) => return diagnostics(channel),
            Err(error) => {
                return Err(unavailable(format_args!("issuer {issuer}: {error}")));
            }
        };
        let outcome = refuse_end(runtime.block_on(serve(channel, workspace, &store, self)));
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
        claude: ClaudeCalls::default(),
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

/// An end that is not the client's: the shim gets `HOST_UNAVAILABLE`, and the log the reason.
fn refuse_end(served: io::Result<()>) -> Result<(), Refusal> {
    served.map_err(|error| unavailable(format_args!("channel ended: {error}")))
}

/// Serve only the connection diagnostic, on a channel without a workspace.
async fn serve_diagnostics(
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    ended(run_diagnostics_on(input, output).await, true)
}

/// Serve the channel until it ends.
async fn serve_until_left(
    host: &mut impl Host,
    route: (&str, bool),
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let served = serve_io(host, route, input, output).await;
    host.close();
    ended(served, host.recovers())
}

/// Log how the client ended a served channel. It may close its end, or leave while the host reads a
/// request or writes a reply, for example a command that its caller stopped. That is no refusal
/// (CL-830). Every other error, and an end after a recheck latched a refusal, stays as it is.
fn ended(served: io::Result<()>, recovers: bool) -> io::Result<()> {
    match served {
        Ok(()) if recovers => log(format_args!("channel ended: its client closed it")),
        Err(error) if client_left(&error, recovers) => log(format_args!("channel ended: its client left ({error})")),
        served => return served,
    }
    Ok(())
}

/// `recovers` is false once a recheck refused the channel (`Host::recovers`).
fn client_left(error: &io::Error, recovers: bool) -> bool {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, UnexpectedEof};
    recovers && matches!(error.kind(), BrokenPipe | ConnectionReset | UnexpectedEof)
}

/// Run the shim front end on the provider's stdio and the broker on `host`.
async fn serve_io(
    host: &mut impl Host,
    (origin, shared_codex): (&str, bool),
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let budget = (shim::DEFAULT_TIMEOUT, host.call_refused());
    let serve = async |connection| recovery::serve_once(host, origin, connection).await;
    serve_channel((origin, shared_codex), budget, (input, output), serve).await
}

struct Sessions<'a> {
    channel: &'a Arc<Channel>,
    workspace: &'a Workspace,
    store: &'a Arc<MachineStore>,
    issuers: &'a Issuers,
    registry: &'a Registry,
    supervisor: Supervisor,
    claude: ClaudeCalls,
    /// `Stager::host_can_capture`: the host can run Git capture.
    host_can_capture: fn() -> bool,
    /// `Cwd::read`: the provider's cwd from the kernel's `/proc/<pid>/cwd` link.
    read_cwd: fn(&Process) -> Result<Cwd, Refusal>,
}

impl Host for Sessions<'_> {
    /// The registration drops with the session, when the channel ends or revokes it.
    type Session = ActiveSession;

    fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        proof::conversation(self, request)
    }

    fn waits_for_proof(&self, request: &Value) -> bool { self.claude.wait_for(request) }

    fn call_refused(&self) -> CallRefused {
        let channel = Arc::clone(self.channel);
        Box::new(move |code, waited, reason| proof::log_refusal(&channel, code, waited, reason))
    }

    async fn recheck(&self) -> Result<(), Refusal> { self.supervisor.check().await }

    /// Only a refusal of the channel latches; `HOST_UNAVAILABLE` never does (CL-742).
    fn recovers(&self) -> bool {
        let state = self.supervisor.is_verified_nonblocking();
        !matches!(state, Err(refusal) if refusal != Refusal::Unavailable)
    }

    fn close(&self) { self.supervisor.close(); }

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
