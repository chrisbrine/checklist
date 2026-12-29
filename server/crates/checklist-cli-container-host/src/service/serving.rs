//! MCP serving on an admitted channel.
mod enrollment;
mod folder;
mod proof;
mod recovery;
#[cfg(test)]
use checklist_cli_host::shim::container::client_left;
#[cfg(test)]
use enrollment::{ended, serve_io};
use enrollment::{refuse_end, serve_diagnostics, serve_until_left, verify_current};
use proof::ClaudeCalls;

use super::workspace::{Cwd, Workspace};
use super::{Channel, diagnostics};
use crate::broker::{Enrollment, Host};
use crate::machine::{Issuers, MachineStore};
use crate::procfs::Process;
use crate::staging::Stager;
use crate::{Refusal, relay};
use checklist_cli_container_relay::{
    ActiveSession, ConversationTarget, RECHECK_BOUND, Registry, Supervisor, Tools, unavailable,
};
use checklist_cli_host::shim::CallRefused;
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::mcp::channel::{BeforeDispatch, BrokerIo, BrokerReply};
use checklist_client::commands::mcp::listing::DeclaredSnapshot;
use serde_json::Value;
use std::{collections::BTreeSet, io, path::Path, sync::Arc};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    runtime::Handle,
    time::Instant,
};
use uuid::Uuid;

pub const STATE_ROOT: &str = "/var/lib/checklist-container-host";
pub struct Stores(Arc<Issuers>, Registry);
impl Stores {
    pub fn open<'a>(
        root: &Path,
        issuers: impl Iterator<Item = &'a str>,
        uid: u32,
        h: &Handle,
    ) -> Self {
        let (stores, registry, names) = (
            Arc::new(Issuers::new(root)),
            Registry::default(),
            issuers.collect::<Vec<_>>(),
        );
        relay::start(h, &stores, &names, &registry, uid);
        let mut unpaired = Vec::new();
        for &iss in &names {
            match stores.get(iss) {
                Ok(store) => unpaired.extend(store.is_none().then_some(iss)),
                Err(e) => eprintln!("checklist-container-host: issuer {iss}: {e}"),
            }
        }
        if !unpaired.is_empty() {
            eprintln!(
                "checklist-container-host: issuers not paired yet: {}",
                unpaired.join(", ")
            );
        }
        Self(stores, registry)
    }
    pub fn registry(&self) -> Registry {
        self.1.clone()
    }
    pub async fn serve_async(&self, channel: Arc<Channel>) -> Result<(), Refusal> {
        let Some(ws) = &channel.workspace else {
            let check = Arc::clone(&channel);
            tokio::task::spawn_blocking(move || check.recheck())
                .await
                .unwrap_or_else(|e| Err(unavailable(e)))?;
            let (i, o) = (channel.requests.reader()?, channel.replies.writer()?);
            return refuse_end(serve_diagnostics(i, o).await);
        };
        let iss = &channel.issuer;
        let store = match self.0.get(iss) {
            Ok(Some(s)) => s,
            Ok(None) => {
                return tokio::task::spawn_blocking(move || diagnostics(&channel))
                    .await
                    .unwrap_or_else(|e| Err(unavailable(e)));
            }
            Err(e) => return Err(unavailable(format_args!("issuer {iss}: {e}"))),
        };
        refuse_end(serve(&channel, ws, &store, self).await)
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
        claude: Arc::new(ClaudeCalls::default()),
        host_can_capture: Stager::host_can_capture,
        read_cwd: Cwd::read,
    };
    let route = (store.origin(), workspace.shared.is_some());
    let res = serve_until_left(&mut host, route, input, output).await;
    if let Some(key) = channel.channel_key() {
        store.declared.remove_async(&key).await;
    }
    res
}
struct Sessions<'a> {
    channel: &'a Arc<Channel>,
    workspace: &'a Workspace,
    store: &'a Arc<MachineStore>,
    issuers: &'a Issuers,
    registry: &'a Registry,
    supervisor: Supervisor,
    claude: Arc<ClaudeCalls>,
    host_can_capture: fn() -> bool,
    read_cwd: fn(&Process) -> Result<Cwd, Refusal>,
}
impl Host for Sessions<'_> {
    type Session = ActiveSession;
    async fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        proof::conversation(self, request).await
    }
    fn waits_for_proof(&self, request: &Value) -> bool {
        self.claude.wait_for(request)
    }
    fn call_refused(&self) -> CallRefused {
        let ch = Arc::clone(self.channel);
        Box::new(move |code, waited, reason| proof::log_refusal(&ch, code, waited, reason))
    }
    async fn recheck(&self) -> Result<(), Refusal> {
        self.supervisor.check().await
    }
    fn recovers(&self) -> bool {
        !matches!(self.supervisor.is_verified_nonblocking(), Err(r) if r != Refusal::Unavailable)
    }
    fn close(&self) {
        self.supervisor.close();
    }
    async fn prepare_discovery(&self) {
        if self.workspace.shared.is_some() {
            let _ = self.supervisor.check().await;
        }
    }
    fn discovery_current(&self) -> bool {
        let Some(shared) = &self.workspace.shared else {
            return true;
        };
        match self
            .supervisor
            .is_verified_nonblocking()
            .and_then(|()| shared.current())
        {
            Ok(_) => true,
            Err(r) => {
                eprintln!(
                    "checklist-container-host: discovery_current failed: {}",
                    r.code()
                );
                false
            }
        }
    }
    fn declared_catalog(&self) -> (DeclaredSnapshot, bool) {
        let key = self.channel.channel_key();
        let snap = key.map_or_else(DeclaredSnapshot::default, |k| self.store.declared.get(&k));
        (snap, self.channel.reconnected)
    }
    fn remember_declared(&self, snapshot: DeclaredSnapshot) {
        if let Some(key) = self.channel.channel_key() {
            self.store.declared.remember_background(&key, snapshot);
        }
    }
    fn stored_catalog(&self) -> Tools {
        let own = self
            .dynamic_folder_path()
            .map(|p| self.store.catalogs.get(&p));
        let schemas = own
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| self.store.catalogs.get(&self.workspace.path));
        self.with_folder_tool(schemas)
    }
    fn git_capture_available(&self) -> bool {
        !self.channel.read_only
            && (self.workspace.git_capture_allowed() || self.dynamic_folder_path().is_some())
            && (self.host_can_capture)()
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
            .is_some_and(|(_, _, s)| s.can_release_checkout())
    }
    async fn enroll(
        &mut self,
        conversation: &ConversationTarget,
        io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        (id, deadline): (&Value, Instant),
    ) -> io::Result<Enrollment<Self::Session>> {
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
        let (sup, sh) = (self.supervisor.clone(), self.workspace.shared.clone());
        let verify = move |r| verify_current(sup.clone(), sh.clone(), thread, r);
        let name = request["params"]["name"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let reply = session
            .exchange(machine, io, verify, request, deadline)
            .await?;
        if let (Some(rec), Some((val, _))) = (NativeRecipient::enrolled(&session.enrolled), &reply)
        {
            self.registry
                .observe_pickup(rec.session, rec.generation, &name, val);
        }
        Ok(reply)
    }
    fn revoke(&mut self, session: &mut Self::Session) {
        session.revoke();
    }
}
impl Sessions<'_> {
    #[cfg(test)]
    async fn verified(&self) -> Result<(), Refusal> {
        enrollment::verify_supervisor(&self.supervisor).await
    }
    async fn current(&self, thread: Uuid, reenroll: bool) -> io::Result<Option<Value>> {
        let (sup, sh) = (self.supervisor.clone(), self.workspace.shared.clone());
        verify_current(sup, sh, thread, reenroll).await
    }
}
#[cfg(test)]
mod tests;
