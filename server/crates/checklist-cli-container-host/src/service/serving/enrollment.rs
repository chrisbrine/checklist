//! Enroll a proved container conversation, establishing its parent first when needed.
use super::folder::FolderRoute;
use super::proof::register_live;
use super::{Channel, MachineStore, Sessions, Stager, Workspace};
use crate::{Refusal, broker::Host, journal::log};
use checklist_cli_container_relay::{
    ActiveSession, CatalogMode, ConversationTarget, EnrollRefusal, ReuseTarget, SessionKey,
    Supervisor, Tools, resume_or_enroll, route_conflict, unavailable,
};
use checklist_cli_host::shim::container::{
    ConnectionBroker, client_left, run_diagnostics_on, serve_channel,
};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{BrokerBinding, Machine, mcp::channel::SourceCapture};
use serde_json::Value;
use std::{io, sync::Arc};
use tokio::io::{AsyncRead, AsyncWrite};
use uuid::Uuid;

type Enrolled = (ActiveSession, Arc<[Value]>);
struct Location<'a> {
    workspace: &'a Workspace,
    binding: &'a BrokerBinding,
}
impl Sessions<'_> {
    pub(super) async fn enroll_target(
        &self,
        machine: Machine,
        target: &ConversationTarget,
    ) -> Result<(ActiveSession, Tools), EnrollRefusal> {
        let fb = self.fallback_binding(target.conversation);
        let fb = fb.ok_or_else(|| EnrollRefusal::other("workspace_binding"))?;
        let FolderRoute { bound, notice } = self
            .resolve_folder(&machine, &fb, target.conversation)
            .await?;
        let (ws, bind) = bound
            .as_ref()
            .map_or((self.workspace, &fb), |(w, b)| (w, b));
        self.channel.mark_dynamic(bound.is_some());
        if let (None, Some(conflict)) = (&bound, &self.channel.conflict) {
            let ch = self.channel;
            let ctx = (
                ch.container.name.as_str(),
                self.workspace.repo_bound,
                ch.issuer.as_str(),
                self.workspace.path.as_str(),
            );
            route_conflict::report_participant(&machine, &fb, ctx, conflict).await;
        }
        let loc = Location {
            workspace: ws,
            binding: bind,
        };
        let (active, schemas) = self.enroll_location(machine, target, &loc).await?;
        let mut tools = self.with_folder_tool(schemas);
        tools.folder = notice;
        Ok((active, tools))
    }
    async fn enroll_location(
        &self,
        machine: Machine,
        target: &ConversationTarget,
        loc: &Location<'_>,
    ) -> Result<Enrolled, EnrollRefusal> {
        let key = self.key(loc.workspace, target.clone());
        if self.channel.read_only {
            return self.enroll_agent(machine, key, loc, None).await;
        }
        let sessions = &self.store.sessions;
        if target.subagent.is_none() {
            let _lease = sessions.acquire_parent_lease(&key).await;
            return self.enroll_agent(machine, key, loc, None).await;
        }
        let root_key = self.key(loc.workspace, ConversationTarget::root(target.conversation));
        let (rk, mut first) = (root_key.clone(), Some(machine));
        let enroll_root = move || async move {
            let m = self.store.machine().await.map_err(EnrollRefusal::other)?;
            drop(self.enroll_agent(m, rk.clone(), loc, None).await?);
            let missing = || EnrollRefusal::other("unverified parent enrollment");
            sessions.parent_session(&rk).ok_or_else(missing)
        };
        let enroll_child = |parent| {
            let (m, key) = (first.take(), key.clone());
            self.enroll_child_step(m, key, loc, parent)
        };
        sessions
            .enroll_child(&root_key, enroll_root, enroll_child, |r| r.stale_parent)
            .await
    }
    async fn enroll_child_step(
        &self,
        first: Option<Machine>,
        key: SessionKey,
        loc: &Location<'_>,
        parent: Uuid,
    ) -> Result<Enrolled, EnrollRefusal> {
        let m = match first {
            Some(m) => m,
            None => self.store.machine().await.map_err(EnrollRefusal::other)?,
        };
        self.enroll_agent(m, key, loc, Some(parent)).await
    }
    fn key(&self, workspace: &Workspace, target: ConversationTarget) -> SessionKey {
        let s = self.channel.provider.container_scope();
        let scope = if self.channel.read_only {
            format!("{s}:ro")
        } else {
            s.to_owned()
        };
        (workspace.path.clone(), scope, target)
    }
    async fn enroll_agent(
        &self,
        machine: Machine,
        key: SessionKey,
        loc: &Location<'_>,
        parent: Option<Uuid>,
    ) -> Result<Enrolled, EnrollRefusal> {
        let conv = key.2.conversation;
        let mut binding = loc.binding.clone();
        binding.subagent = key.2.subagent.clone();
        binding.parent_session = parent.map(|id| id.to_string());
        binding.validate().map_err(EnrollRefusal::other)?;
        let (sup, sh) = (self.supervisor.clone(), self.workspace.shared.clone());
        let verify = move |r| verify_current(sup.clone(), sh.clone(), conv, r);
        let make_source = || stager(self.channel, loc.workspace, self.store, conv);
        let mode = catalog_mode(self.channel.read_only, loc.workspace.git_capture_allowed());
        let target = ReuseTarget {
            sessions: Arc::clone(&self.store.sessions),
            catalogs: &self.store.catalogs,
            key,
            catalog_mode: mode,
        };
        let reg = |s: &checklist_client::commands::mcp::channel::SharedEnrollment| {
            register_live(self.channel, self.registry, &loc.workspace.path, s)
        };
        let (mut active, schemas) =
            resume_or_enroll(target, machine, &binding, verify, make_source, reg).await?;
        let rec = active
            .parts()
            .and_then(|(_, _, s)| NativeRecipient::enrolled(&s.enrolled));
        let Some(rec) = rec else {
            active.revoke();
            return Err(EnrollRefusal::other("unverified enrollment identity"));
        };
        active.record_parent(rec.session, rec.generation);
        Ok((active, schemas))
    }
}
pub(super) fn catalog_mode(read_only: bool, git_allowed: bool) -> CatalogMode {
    if !read_only && git_allowed {
        CatalogMode::Full
    } else {
        CatalogMode::PreserveCapture
    }
}
fn stager(
    ch: &Arc<Channel>,
    ws: &Workspace,
    store: &Arc<MachineStore>,
    thread: Uuid,
) -> Option<Arc<dyn SourceCapture>> {
    let root = (!ch.read_only).then(|| ws.capture_root()).flatten()?;
    let built = Stager::new(
        ch.proc.clone(),
        ch.parent,
        &ch.container.name,
        root,
        ch.user,
        Arc::clone(store),
    );
    match built {
        Ok(s) => Some(Arc::new(s.with_channel(
            ch,
            ws.shared.clone(),
            thread,
            ws.git_capture_allowed(),
        ))),
        Err(e) => {
            eprintln!("checklist-container-host: no file staging: {e}");
            None
        }
    }
}
pub(super) async fn verify_supervisor(sup: &Supervisor) -> Result<(), Refusal> {
    let ok = || !matches!(sup.is_verified_nonblocking(), Err(r) if r != Refusal::Unavailable);
    match sup.check().await {
        Err(Refusal::Unavailable) if ok() => sup.check().await,
        out => out,
    }
}
pub(super) async fn verify_current(
    sup: Supervisor,
    shared: Option<crate::conversation::codex_workspace::SharedHost>,
    thread: Uuid,
    reenroll: bool,
) -> io::Result<Option<Value>> {
    if reenroll {
        return Err(io::Error::other("container conversation must enroll again"));
    }
    let check = match (verify_supervisor(&sup).await, shared) {
        (Ok(()), Some(sh)) => tokio::task::spawn_blocking(move || sh.check(thread))
            .await
            .unwrap_or_else(|e| Err(unavailable(e))),
        (out, _) => out,
    };
    check.map(|()| None).map_err(|r| {
        eprintln!(
            "checklist-container-host: native proof failed thread={thread} reason={}",
            r.code()
        );
        io::Error::other(r.code())
    })
}
pub(super) fn refuse_end(served: io::Result<()>) -> Result<(), Refusal> {
    served.map_err(|e| unavailable(format_args!("channel ended: {e}")))
}
pub(super) async fn serve_diagnostics(
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    ended(run_diagnostics_on(input, output).await, true)
}
pub(super) async fn serve_until_left(
    host: &mut impl Host,
    route: (&str, bool),
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let served = serve_io(host, route, input, output).await;
    host.close();
    ended(served, host.recovers())
}
pub(super) fn ended(served: io::Result<()>, recovers: bool) -> io::Result<()> {
    match served {
        Ok(()) if recovers => log(format_args!("channel ended: its client closed it")),
        Err(e) if client_left(&e, recovers) => {
            log(format_args!("channel ended: its client left ({e})"))
        }
        served => return served,
    }
    Ok(())
}
struct HostBroker<'a, H>(&'a mut H, &'a str);
impl<H: Host> ConnectionBroker for HostBroker<'_, H> {
    async fn serve(&mut self, conn: tokio::net::UnixStream) -> io::Result<bool> {
        super::recovery::serve_once(self.0, self.1, conn).await
    }
}
pub(super) async fn serve_io(
    host: &mut impl Host,
    route: (&str, bool),
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let budget = (
        checklist_cli_host::shim::DEFAULT_TIMEOUT,
        host.call_refused(),
    );
    serve_channel(route, budget, (input, output), HostBroker(host, route.0)).await
}
