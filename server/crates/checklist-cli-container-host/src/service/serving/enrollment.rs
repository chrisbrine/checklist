//! Enroll a proved container conversation, establishing its parent first when needed.

use super::{Channel, Host, MachineStore, Sessions, Stager, Workspace, proof::register_live};
use checklist_cli_container_relay::{
    ActiveSession, ConversationTarget, ReuseTarget, SessionKey, resume_or_enroll, route_conflict,
};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{BrokerBinding, Machine, mcp::channel::SourceCapture};
use serde_json::Value;
use std::{fmt, sync::Arc};
use uuid::Uuid;

type Enrolled = (ActiveSession, Vec<Value>);
type Loc<'a> = (&'a Workspace, &'a BrokerBinding);

struct EnrollError(String, bool);

impl EnrollError {
    fn other(e: impl fmt::Display) -> Self {
        Self(e.to_string(), false)
    }
}

impl fmt::Display for EnrollError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Sessions<'_> {
    pub(super) async fn enroll_target(
        &self,
        machine: Machine,
        target: &ConversationTarget,
    ) -> Result<Enrolled, Box<dyn fmt::Display>> {
        let res = self.enroll_inner(machine, target).await;
        res.map_err(|e| Box::new(e) as Box<dyn fmt::Display>)
    }

    async fn enroll_inner(
        &self,
        machine: Machine,
        target: &ConversationTarget,
    ) -> Result<Enrolled, EnrollError> {
        let err = || EnrollError::other("workspace_binding");
        let fallback = self.fallback_binding(target.conversation).ok_or_else(err)?;
        let selected = self
            .resolve_folder(&machine, &fallback, target.conversation)
            .await;
        let selected = selected.map_err(EnrollError::other)?;
        let loc = selected
            .as_ref()
            .map_or((self.workspace, &fallback), |(w, b)| (w, b));
        self.channel.mark_dynamic(selected.is_some());
        if let (None, Some(conflict)) = (&selected, &self.channel.conflict) {
            let ch = self.channel;
            let ctx = (
                ch.container.name.as_str(),
                self.workspace.repo_bound,
                ch.issuer.as_str(),
                self.workspace.path.as_str(),
            );
            route_conflict::report_participant(&machine, &fallback, ctx, conflict).await;
        }
        let (active, mut schemas) = self.enroll_location(machine, target, loc).await?;
        self.add_folder_tool(&mut schemas);
        if selected.is_some()
            && let Ok(mut notice) = self.notice.lock()
        {
            notice.observe_dynamic(&schemas, self.git_capture_available());
        }
        Ok((active, schemas))
    }

    async fn enroll_location(
        &self,
        machine: Machine,
        target: &ConversationTarget,
        loc: Loc<'_>,
    ) -> Result<Enrolled, EnrollError> {
        let key = self.key(loc.0, target.clone());
        if self.channel.read_only {
            return self.enroll_agent(machine, key, loc, None).await;
        }
        let sessions = &self.store.sessions;
        if target.subagent.is_none() {
            let _lease = sessions.acquire_parent_lease(&key).await;
            return self.enroll_agent(machine, key, loc, None).await;
        }
        let root_key = self.key(loc.0, ConversationTarget::root(target.conversation));
        let mut first = Some(machine);
        let enroll_root = async || {
            let m = self.store.machine().await.map_err(EnrollError::other)?;
            drop(self.enroll_agent(m, root_key.clone(), loc, None).await?);
            let err = || EnrollError::other("unverified parent enrollment");
            sessions.parent_session(&root_key).ok_or_else(err)
        };
        let enroll_child = async |parent| {
            let m = match first.take() {
                Some(m) => m,
                None => self.store.machine().await.map_err(EnrollError::other)?,
            };
            self.enroll_agent(m, key.clone(), loc, Some(parent)).await
        };
        sessions
            .enroll_child(&root_key, enroll_root, enroll_child, |e: &EnrollError| e.1)
            .await
    }

    fn key(&self, workspace: &Workspace, target: ConversationTarget) -> SessionKey {
        let s = self.channel.provider.container_scope();
        let scope = if self.channel.read_only {
            format!("{s}:ro")
        } else {
            s.into()
        };
        (workspace.path.clone(), scope, target)
    }

    async fn enroll_agent(
        &self,
        machine: Machine,
        key: SessionKey,
        (ws, tmpl): Loc<'_>,
        parent: Option<Uuid>,
    ) -> Result<Enrolled, EnrollError> {
        let thread = key.2.conversation;
        let mut binding = tmpl.clone();
        binding.subagent = key.2.subagent.clone();
        binding.parent_session = parent.map(|id| id.to_string());
        binding.validate().map_err(EnrollError::other)?;
        let verify = async |reenroll| self.current(thread, reenroll);
        let make_source = || stager(self.channel, ws, self.store, thread);
        let sessions = Arc::clone(&self.store.sessions);
        let target = ReuseTarget {
            sessions,
            catalogs: &self.store.catalogs,
            key,
        };
        let reg = |s: &_| register_live(self.channel, self.registry, s);
        let res = resume_or_enroll(target, machine, &binding, verify, make_source, reg).await;
        let (mut active, schemas) =
            res.map_err(|e| EnrollError(e.to_string(), e.may_be_stale_parent()))?;
        let Some(r) = active
            .parts()
            .and_then(|(_, _, s)| NativeRecipient::enrolled(&s.enrolled))
        else {
            active.revoke();
            return Err(EnrollError::other("unverified enrollment identity"));
        };
        active.record_parent(r.session, r.generation);
        Ok((active, schemas))
    }
}

fn stager(
    ch: &Arc<Channel>,
    ws: &Workspace,
    store: &Arc<MachineStore>,
    thread: Uuid,
) -> Option<Arc<dyn SourceCapture>> {
    if ch.read_only {
        return None;
    }
    let root = ws.capture_root()?;
    let s = Stager::new(
        ch.proc.clone(),
        ch.parent,
        &ch.container.name,
        root,
        ch.user,
        Arc::clone(store),
    );
    let s = s
        .map_err(|e| eprintln!("checklist-container-host: no file staging: {e}"))
        .ok()?;
    Some(Arc::new(s.with_channel(
        ch,
        ws.shared.clone(),
        thread,
        ws.git_capture_allowed(),
    )))
}
