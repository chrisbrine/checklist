//! Enroll a proved container conversation, establishing its parent first when needed.

use super::{Channel, MachineStore, Sessions, Stager, Workspace, proof::register_live};
use checklist_cli_container_relay::{
    ActiveSession, CatalogMode, ConversationTarget, EnrollmentFailure, ReuseTarget, SessionKey,
    Tools, resume_or_enroll, route_conflict,
};
use checklist_cli_native_proof::desktop::NativeRecipient;
use checklist_client::commands::{BrokerBinding, Machine, mcp::channel::SourceCapture};
use serde_json::Value;
use std::{fmt, sync::Arc};
use uuid::Uuid;

/// An enrolled session and its shared catalog, interned once by `resume_or_enroll`.
type Enrolled = (ActiveSession, Arc<[Value]>);

struct Location<'a> {
    workspace: &'a Workspace,
    binding: &'a BrokerBinding,
}

struct EnrollError(String, bool);

impl EnrollError {
    fn other(error: impl fmt::Display) -> Self {
        Self(error.to_string(), false)
    }

    fn from_enrollment(error: EnrollmentFailure) -> Self {
        Self(error.to_string(), error.may_be_stale_parent())
    }

    fn may_be_stale_parent(&self) -> bool {
        self.1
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
    ) -> Result<(ActiveSession, Tools), Box<dyn fmt::Display>> {
        self.enroll_target_inner(machine, target)
            .await
            .map_err(|error| Box::new(error) as Box<dyn fmt::Display>)
    }

    async fn enroll_target_inner(
        &self,
        machine: Machine,
        target: &ConversationTarget,
    ) -> Result<(ActiveSession, Tools), EnrollError> {
        let fallback = self
            .fallback_binding(target.conversation)
            .ok_or_else(|| EnrollError::other("workspace_binding"))?;
        let selected = self
            .resolve_folder(&machine, &fallback, target.conversation)
            .await
            .map_err(EnrollError::other)?;
        let (workspace, binding) = selected
            .as_ref()
            .map_or((self.workspace, &fallback), |(workspace, binding)| {
                (workspace, binding)
            });
        self.channel.mark_dynamic(selected.is_some());
        if let (None, Some(conflict)) = (&selected, &self.channel.conflict) {
            let ctx = (
                self.channel.container.name.as_str(),
                self.workspace.repo_bound,
                self.channel.issuer.as_str(),
                self.workspace.path.as_str(),
            );
            route_conflict::report_participant(&machine, &fallback, ctx, conflict).await;
        }
        let location = Location { workspace, binding };
        let (active, schemas) = self.enroll_location(machine, target, &location).await?;
        Ok((active, self.with_folder_tool(schemas)))
    }

    async fn enroll_location(
        &self,
        machine: Machine,
        target: &ConversationTarget,
        location: &Location<'_>,
    ) -> Result<Enrolled, EnrollError> {
        let key = self.key(location.workspace, target.clone());
        if self.channel.read_only {
            return self.enroll_agent(machine, key, location, None).await;
        }
        let sessions = &self.store.sessions;
        if target.subagent.is_none() {
            let _lease = sessions.acquire_parent_lease(&key).await;
            return self.enroll_agent(machine, key, location, None).await;
        }
        let root_key = self.key(
            location.workspace,
            ConversationTarget::root(target.conversation),
        );
        let mut first_machine = Some(machine);
        sessions
            .enroll_child(
                &root_key,
                async || {
                    let machine = self.store.machine().await.map_err(EnrollError::other)?;
                    let (root, _) = self
                        .enroll_agent(machine, root_key.clone(), location, None)
                        .await?;
                    drop(root);
                    sessions
                        .parent_session(&root_key)
                        .ok_or_else(|| EnrollError::other("unverified parent enrollment"))
                },
                async |parent| {
                    let machine = match first_machine.take() {
                        Some(machine) => machine,
                        None => self.store.machine().await.map_err(EnrollError::other)?,
                    };
                    self.enroll_agent(machine, key.clone(), location, Some(parent))
                        .await
                },
                EnrollError::may_be_stale_parent,
            )
            .await
    }

    fn key(&self, workspace: &Workspace, target: ConversationTarget) -> SessionKey {
        let scope = self.channel.provider.container_scope();
        let scope = if self.channel.read_only {
            format!("{scope}:ro")
        } else {
            scope.to_owned()
        };
        (workspace.path.clone(), scope, target)
    }

    async fn enroll_agent(
        &self,
        machine: Machine,
        key: SessionKey,
        location: &Location<'_>,
        parent: Option<Uuid>,
    ) -> Result<Enrolled, EnrollError> {
        let conversation = key.2.conversation;
        let mut binding = location.binding.clone();
        binding.subagent = key.2.subagent.clone();
        binding.parent_session = parent.map(|id| id.to_string());
        binding.validate().map_err(EnrollError::other)?;
        let verify = async |reenroll| self.current(conversation, reenroll).await;
        let make_source = || stager(self.channel, location.workspace, self.store, conversation);
        let target = ReuseTarget {
            sessions: Arc::clone(&self.store.sessions),
            catalogs: &self.store.catalogs,
            key,
            catalog_mode: catalog_mode(
                self.channel.read_only,
                location.workspace.git_capture_allowed(),
            ),
        };
        let (mut active, schemas) =
            resume_or_enroll(target, machine, &binding, verify, make_source, |s| {
                register_live(self.channel, self.registry, &location.workspace.path, s)
            })
            .await
            .map_err(EnrollError::from_enrollment)?;
        let Some(recipient) = active
            .parts()
            .and_then(|(_, _, s)| NativeRecipient::enrolled(&s.enrolled))
        else {
            active.revoke();
            return Err(EnrollError::other("unverified enrollment identity"));
        };
        active.record_parent(recipient.session, recipient.generation);
        Ok((active, schemas))
    }
}

pub(super) fn catalog_mode(read_only: bool, git_capture_allowed: bool) -> CatalogMode {
    if !read_only && git_capture_allowed {
        CatalogMode::Full
    } else {
        CatalogMode::PreserveCapture
    }
}

fn stager(
    channel: &Arc<Channel>,
    workspace: &Workspace,
    store: &Arc<MachineStore>,
    thread: Uuid,
) -> Option<Arc<dyn SourceCapture>> {
    if channel.read_only {
        return None;
    }
    let root = workspace.capture_root()?;
    let stager = Stager::new(
        channel.proc.clone(),
        channel.parent,
        &channel.container.name,
        root,
        channel.user,
        Arc::clone(store),
    );
    match stager {
        Ok(stager) => Some(Arc::new(stager.with_channel(
            channel,
            workspace.shared.clone(),
            thread,
            workspace.git_capture_allowed(),
        ))),
        Err(error) => {
            eprintln!("checklist-container-host: no file staging: {error}");
            None
        }
    }
}
