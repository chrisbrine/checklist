//! MCP serving on an admitted channel.
//!
//! The shim front end runs on the provider's own stdio; the container broker runs on
//! the other end of a socket pair. Unpaired issuers stay in diagnostics mode.

mod enrollment;
mod folder;
mod notice;
mod proof;
use notice::{CatalogNotice, NoticeWriter};
use proof::{claude, codex, required_thread};

use super::{Channel, diagnostics, workspace::Workspace};
use crate::admission::ProviderKind;
use crate::broker::{self, Enrollment, Host};
use crate::machine::{Issuers, MachineStore};
use crate::{Refusal, conversation, procfs::Process, relay, staging::Stager};
use checklist_cli_container_relay::{ActiveSession, ConversationTarget, Registry};
use checklist_cli_host::shim::{self, container::run_diagnostics_on, container::run_on};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::mcp::channel::{BeforeDispatch, BrokerIo, BrokerReply};
use serde_json::Value;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufRead, AsyncRead, AsyncWrite, BufReader};
use tokio::{net::UnixStream, time::Instant};
use uuid::Uuid;

/// The directory that holds one machine state directory for each issuer.
pub const STATE_ROOT: &str = "/var/lib/checklist-container-host";

/// The machine state of each provisioned issuer, and the sessions of the live channels.
pub struct Stores(Arc<Issuers>, Registry);

impl Stores {
    /// Check `<root>/<issuer>/machine.json` of each issuer. Unpaired issuers stay in
    /// diagnostics mode until pairing writes the file; malformed files refuse that issuer.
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
            let list = unpaired.join(", ");
            eprintln!("checklist-container-host: issuers not paired yet: {list}");
        }
        Self(stores, registry)
    }

    /// Serve MCP on the channel until the provider or the broker closes it.
    pub fn serve(&self, ch: &Arc<Channel>) -> Result<(), Refusal> {
        let mut rt = tokio::runtime::Builder::new_current_thread();
        let rt = rt.enable_all().build()?;
        let Some(ws) = &ch.workspace else {
            ch.recheck()?;
            let diag = run_diagnostics_on(ch.requests.reader()?, ch.replies.writer()?);
            return rt.block_on(diag).map_err(Refusal::from);
        };
        let store = match self.0.get(&ch.issuer) {
            Ok(Some(store)) => store,
            Ok(None) => return diagnostics(ch),
            Err(error) => {
                eprintln!("checklist-container-host: issuer {}: {error}", ch.issuer);
                return Err(Refusal::Unavailable);
            }
        };
        let res = rt.block_on(serve(ch, ws, &store, self));
        res.map_err(Refusal::from)
    }
}

async fn serve(
    ch: &Arc<Channel>,
    ws: &Workspace,
    store: &Arc<MachineStore>,
    s: &Stores,
) -> io::Result<()> {
    let notice = Arc::new(Mutex::new(CatalogNotice::default()));
    let out = NoticeWriter::new(ch.replies.writer()?, Arc::clone(&notice));
    let mut host = Sessions {
        channel: ch,
        workspace: ws,
        store,
        issuers: &s.0,
        registry: &s.1,
        pinned_claude: Cell::new(None),
        host_can_capture: Stager::host_can_capture,
        notice,
    };
    let (input, origin, shared) = (ch.requests.reader()?, store.origin(), ws.shared.is_some());
    serve_io(&mut host, (origin, shared), input, out).await
}

async fn serve_io<H: Host>(
    host: &mut H,
    (origin, shared): (&str, bool),
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let (front, back) = UnixStream::pair()?;
    let shim = shim::Channel::from_container_stream(front, origin, shared);
    let front_end = run_on(shim, shim::DEFAULT_TIMEOUT, input, output);
    let (reader, mut writer) = back.into_split();
    let mut reader = BufReader::new(reader);
    let back_end = broker::serve(host, origin, &mut reader, &mut writer);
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
    host_can_capture: fn() -> bool,
    notice: Arc<Mutex<CatalogNotice>>,
}

impl Host for Sessions<'_> {
    /// The registration drops with the session, when the channel ends or revokes it.
    type Session = ActiveSession;

    fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        if self.channel.read_only {
            let name = &self.channel.container.name;
            let id = super::read_only::conversation_id(name, &self.workspace.path);
            return Ok(ConversationTarget::root(id));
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
        self.channel.recheck()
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
        let dyn_path = self.dynamic_folder_path();
        let dynamic = dyn_path
            .map(|p| self.store.catalogs.get(&p))
            .filter(|s| !s.is_empty());
        let mut schemas = dynamic.unwrap_or_else(|| self.store.catalogs.get(&self.workspace.path));
        self.add_folder_tool(&mut schemas);
        schemas
    }

    fn git_capture_available(&self) -> bool {
        let allowed = self.workspace.git_capture_allowed() || self.dynamic_folder_path().is_some();
        !self.channel.read_only && allowed && (self.host_can_capture)()
    }

    fn read_only(&self) -> bool {
        self.channel.read_only
    }

    fn held_conversations(&self, deadline: Instant) -> Option<BTreeSet<Uuid>> {
        let shared = self.workspace.shared.as_ref()?;
        shared.held_threads(deadline.into_std())
    }

    fn can_release_checkout(&self, session: &mut Self::Session) -> bool {
        let parts = session.parts();
        parts.is_some_and(|(_, _, s)| s.can_release_checkout())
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
            let enrolled = &session.enrolled;
            return self
                .bind_folder(thread, enrolled, io, request, deadline)
                .await;
        }
        let verify = async |reenroll| self.current(thread, reenroll);
        let name = request["params"]["name"].as_str().unwrap_or("").to_owned();
        let reply = session
            .exchange(machine, io, verify, request, deadline)
            .await?;
        if let (Some(r), Some((val, _))) = (NativeRecipient::enrolled(&session.enrolled), &reply) {
            self.registry
                .observe_pickup(r.session, r.generation, &name, val);
        }
        Ok(reply)
    }

    fn revoke(&mut self, session: &mut Self::Session) {
        session.revoke();
    }
}

impl Sessions<'_> {
    fn prove_claude(&self, proc: &Process, req: &Value) -> Result<ConversationTarget, Refusal> {
        let target = claude(proc, req, self.pinned_claude.get())?;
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
        let check_t = |()| shared.map_or(Ok(()), |s| s.check(thread));
        self.recheck()
            .and_then(check_t)
            .map(|()| None)
            .map_err(|r| {
                let c = r.code();
                eprintln!(
                    "checklist-container-host: native proof failed thread={thread} reason={c}"
                );
                io::Error::other(c)
            })
    }
}

#[cfg(test)]
mod tests;
