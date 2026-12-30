use super::*;
use crate::assembly::live_actions::locked_project_actions;
const NATIVE_HANDOFF_WORKER_COMMANDS: &[&str] = &["codex_thread_start", "session_attach_task"];
type AgentBoxed<'a, E = Error> = futures_util::future::BoxFuture<'a, Result<Receipt, E>>;

fn agent_stored_command<'a>(subject: &'a Subject, scope: Scope<'a>, cmd: &AgentCommand<'a>, removes_content: bool) -> Result<Command<'a>, Error> {
    let method = cmd.action.method;
    Ok(Command {
        caller: subject.caller(), scope, method, wire_id: cmd.mutation.command_id, proof: cmd.mutation.admission,
        digest: CommandDigest::from_normalized(method, Some(cmd.project), cmd.args)?,
        legacy_digest: None, removal_scope: RemovalScope::Project, removes_content,
    })
}

fn default_agent_prep<'a>(project: &'a str, method: &str, preparation: Option<&'a dyn WorkflowPrepare>) -> Option<Preparation<'a>> {
    preparation.map(Preparation::Workflow).or_else(|| {
        (method == checklist_store_native::source_capture::METHOD || NATIVE_HANDOFF_WORKER_COMMANDS.contains(&method))
            .then_some(Preparation::ProjectWork(project))
    })
}

impl IdentityService {
    pub async fn submit_agent<'a, F>(
        &'a self,
        access: &'a str,
        command: AgentCommand<'a>,
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(
            &'db mut PgConnection,
        ) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        if command.mutation.signature.is_some() {
            return Err(Error::Unauthorized);
        }
        let prep = default_agent_prep(command.project, command.action.method, None);
        self.run_agent_with_optional_scope((access, command), prep, None, false, apply)
            .await
    }

    pub fn submit_agent_boxed<'a, C, F>(
        &'a self,
        access: &'a str,
        command: AgentCommand<'a>,
        context: C,
        apply: F,
    ) -> AgentBoxed<'a>
    where
        C: Send + 'static,
        F: for<'db> FnMut(&'db mut PgConnection, &'db mut C) -> CommandFuture<'db> + Send + 'static,
    {
        self.submit_prepared_agent_scoped_boxed((access, command), None, None, context, apply)
    }

    /// The communication callback receives the exact authority chosen for admission.
    pub fn submit_agent_communication<'a, C, F>(
        &'a self,
        access: &'a str,
        command: AgentCommand<'a>,
        context: C,
        apply: F,
    ) -> AgentBoxed<'a, AuthError>
    where
        C: Send + 'static,
        F: for<'db> FnMut(&'db mut PgConnection, &'db mut C, &'db Subject, bool) -> CommandFuture<'db>
            + Send
            + 'static,
    {
        Box::pin(self.run_agent_communication(access, command, context, apply))
    }

    async fn run_agent_communication<C: Send + 'static>(
        &self,
        access: &str,
        command: AgentCommand<'_>,
        mut context: C,
        mut apply: impl for<'db> FnMut(
            &'db mut PgConnection,
            &'db mut C,
            &'db Subject,
            bool,
        ) -> CommandFuture<'db>
        + Send
        + 'static,
    ) -> Result<Receipt, AuthError> {
        validate_args(command.args)?;
        let (subject, observed) = self
            .agent_command_scope(access, command.project, command.action)
            .await?;
        let scope = observed.bind(command.project, command.action.method);
        let designated = scope.designated_method().is_some();
        let actor = subject.clone();
        let prep = default_agent_prep(command.project, command.action.method, None);
        self.submit_agent_scoped(
            (access, command),
            prep,
            (&subject, scope),
            false,
            async move |db| apply(db, &mut context, &actor, designated).await,
        )
        .await
        .map_err(AuthError::from)
    }

    pub fn submit_prepared_agent_scoped_boxed<'a, C, F>(
        &'a self,
        (access, command): (&'a str, AgentCommand<'a>),
        preparation: Option<&'a dyn WorkflowPrepare>,
        scoped: Option<(&'a Subject, Scope<'a>)>,
        mut context: C,
        mut apply: F,
    ) -> AgentBoxed<'a>
    where
        C: Send + 'static,
        F: for<'db> FnMut(&'db mut PgConnection, &'db mut C) -> CommandFuture<'db> + Send + 'static,
    {
        let prep = default_agent_prep(command.project, command.action.method, preparation);
        Box::pin(self.run_agent_with_optional_scope(
            (access, command),
            prep,
            scoped,
            false,
            async move |db| apply(db, &mut context).await,
        ))
    }

    async fn run_agent_with_optional_scope<F>(
        &self,
        (access, command): (&str, AgentCommand<'_>),
        preparation: Option<Preparation<'_>>,
        scoped: Option<(&Subject, Scope<'_>)>,
        removes_content: bool,
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(&'db mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        validate_args(command.args)?;
        let owned;
        let (subject, scope) = match scoped {
            Some(pair) => pair,
            None => {
                owned = self
                    .subject_scope(access, Audience::Agent, Some(command.project))
                    .await?;
                (&owned.0, owned.1)
            }
        };
        self.submit_agent_scoped(
            (access, command),
            preparation,
            (subject, CommandScope::Ordinary(scope)),
            removes_content,
            apply,
        )
        .await
    }

    pub(super) async fn submit_agent_scoped<F>(
        &self,
        (access, command): (&str, AgentCommand<'_>),
        preparation: Option<Preparation<'_>>,
        (subject, scope): (&Subject, CommandScope<'_>),
        removes_content: bool,
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(&'db mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let policy = Policy {
            service: self,
            access,
            authority: Authority::Agent(Some(command.action)),
            preparation,
        };
        let stored = agent_stored_command(subject, scope.grant_scope(), &command, removes_content)?;
        self.admission
            .submit_in_scope(&stored, scope, &policy, apply)
            .await
    }

    pub async fn agent_project_scope<'a>(&self, access: &str, project: &'a str) -> Result<(Subject, Scope<'a>), AuthError> {
        self.subject_scope(access, Audience::Agent, Some(project)).await
    }

    pub fn submit_project_agent_scoped<'a, F>(
        &'a self,
        access: &'a str,
        command: AgentCommand<'a>,
        scoped: (&'a Subject, Scope<'a>),
        prepare_work: bool,
        apply: F,
    ) -> AgentBoxed<'a, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection) -> CommandFuture<'db> + Send + 'static,
    {
        Box::pin(self.run_project_agent(access, command, Some(scoped), prepare_work, apply))
    }

    pub fn submit_project_agent<'a, F>(
        &'a self,
        access: &'a str,
        command: AgentCommand<'a>,
        prepare_work: bool,
        apply: F,
    ) -> AgentBoxed<'a, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection) -> CommandFuture<'db> + Send + 'static,
    {
        Box::pin(self.run_project_agent(access, command, None, prepare_work, apply))
    }

    async fn run_project_agent<F>(
        &self,
        access: &str,
        command: AgentCommand<'_>,
        scoped: Option<(&Subject, Scope<'_>)>,
        prepare_work: bool,
        mut apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection) -> CommandFuture<'db> + Send + 'static,
    {
        let prep =
            project_write_preparation(command.action.method, Some(command.project), prepare_work)?;
        let removes = command.action.method == "epic_delete";
        self.run_agent_with_optional_scope(
            (access, command),
            prep,
            scoped,
            removes,
            async move |db| apply(db).await,
        )
        .await
        .map_err(AuthError::from)
    }

    pub async fn agent_receipt(&self, access: &str, project: &str, action: AgentAction, id: &str) -> Result<Receipt, Error> {
        let (subject, observed) = self.agent_command_scope(access, project, action).await?;
        let scope = observed.bind(project, action.method);
        let policy = Policy { service: self, access, authority: Authority::Agent(Some(action)), preparation: None };
        self.admission.command_status_in_scope(subject.caller(), scope, id, &policy).await
    }

    async fn begin_checked(&self, lane: Lane, access: &str, audience: Audience) -> Result<(sqlx::Transaction<'static, sqlx::Postgres>, Subject), AuthError> {
        let (mut tx, inst) = self.primary.begin(lane).await?;
        let subject = self.check_access(&mut tx, access, audience, inst.authority_epoch).await?;
        Ok((tx, subject))
    }

    pub(super) async fn agent_command_scope(
        &self,
        access: &str,
        project: &str,
        action: AgentAction,
    ) -> Result<(Subject, AgentScope), AuthError> {
        if let Some(scoped) = self.scoped_agent_command_scope(access, project) {
            return Ok(scoped);
        }
        let (mut tx, subject) = self
            .begin_checked(Lane::Read, access, Audience::Agent)
            .await?;
        let scope = agent_scope(&mut tx, &subject, project, action).await?;
        tx.commit().await.map_err(Error::from)?;
        Ok((subject, scope))
    }

    pub async fn with_agent_authority<T, F>(&self, access: &str, project: &str, action: AgentAction, read: F) -> Result<T, Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    {
        let (mut tx, subject) = self
            .begin_checked(Lane::Snapshot, access, Audience::Agent)
            .await?;
        let live = locked_project_actions(&mut tx, subject.issuer_id(), project)
            .await?
            .ok_or(Error::Unauthorized)?;
        if !live.permits(action) {
            return Err(Error::Unauthorized);
        }
        let result = read(&mut tx).await?;
        tx.commit().await?;
        Ok(result)
    }

    pub(super) async fn subject_scope<'a>(&self, access: &str, audience: Audience, project: Option<&'a str>) -> Result<(Subject, Scope<'a>), AuthError> {
        if let Some(scoped) = self.scoped_agent_scope(access, audience, project) {
            return Ok(scoped);
        }
        let (mut tx, subject) = self.begin_checked(Lane::Read, access, audience).await?;
        let scope = match project {
            Some(id) => Scope::Project { id, grant_generation: project_generation(&mut tx, &subject, id).await? },
            None => Scope::Installation,
        };
        tx.commit().await?;
        Ok((subject, scope))
    }
}
