use super::*;
use checklist_store_identity_service::assembly::live_actions::locked_project_actions;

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
        self.submit_agent_with_preparation(access, command, None, apply)
            .await
    }

    pub fn submit_agent_boxed<'a, C, F>(
        &'a self,
        access: &'a str,
        command: AgentCommand<'a>,
        context: C,
        apply: F,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, Error>>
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
        mut context: C,
        mut apply: F,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, AuthError>>
    where
        C: Send + 'static,
        F: for<'db> FnMut(&'db mut PgConnection, &'db mut C, &'db Subject, bool) -> CommandFuture<'db>
            + Send
            + 'static,
    {
        Box::pin(async move {
            validate_args(command.args)?;
            let (subject, observed) = self.agent_command_scope(access, command.project, command.action).await?;
            let scope = observed.bind(command.project, command.action.method);
            let designated = scope.designated_method().is_some();
            let actor = subject.clone();
            self.submit_agent_scoped(access, command, None, (&subject, scope), async move |db| {
                apply(db, &mut context, &actor, designated).await
            })
            .await
            .map_err(AuthError::from)
        })
    }

    pub fn submit_prepared_agent_scoped_boxed<'a, C, F>(
        &'a self,
        (access, command): (&'a str, AgentCommand<'a>),
        preparation: Option<&'a WorkflowPreparation>,
        scoped: Option<(&'a Subject, Scope<'a>)>,
        mut context: C,
        mut apply: F,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, Error>>
    where
        C: Send + 'static,
        F: for<'db> FnMut(&'db mut PgConnection, &'db mut C) -> CommandFuture<'db> + Send + 'static,
    {
        Box::pin(self.run_agent_with_optional_scope((access, command), preparation, scoped, async move |db| {
            apply(db, &mut context).await
        }))
    }

    async fn run_agent_with_optional_scope<F>(
        &self,
        (access, command): (&str, AgentCommand<'_>),
        preparation: Option<&WorkflowPreparation>,
        scoped: Option<(&Subject, Scope<'_>)>,
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(&'db mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        validate_args(command.args)?;
        if let Some((subject, scope)) = scoped {
            return self.submit_agent_scoped(access, command, preparation, (subject, CommandScope::Ordinary(scope)), apply).await;
        }
        let (subject, scope) = self.subject_scope(access, Audience::Agent, Some(command.project)).await?;
        self.submit_agent_scoped(access, command, preparation, (&subject, CommandScope::Ordinary(scope)), apply).await
    }

    pub(super) async fn submit_agent_with_preparation<'a, F>(
        &'a self,
        access: &'a str,
        command: AgentCommand<'a>,
        preparation: Option<&'a WorkflowPreparation>,
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(&'db mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        self.run_agent_with_optional_scope((access, command), preparation, None, apply).await
    }

    pub(super) async fn submit_agent_scoped<F>(
        &self,
        access: &str,
        command: AgentCommand<'_>,
        preparation: Option<&WorkflowPreparation>,
        (subject, scope): (&Subject, CommandScope<'_>),
        apply: F,
    ) -> Result<Receipt, Error>
    where
        F: for<'db> AsyncFnMut(&'db mut PgConnection) -> Result<TransactionWork<CommandOutcome>, Error>,
    {
        let AgentCommand { project, action, mutation, args } = command;
        let policy = Policy {
            service: self,
            access,
            authority: Authority::Agent(Some(action)),
            preparation: preparation.map(Preparation::Workflow).or_else(|| {
                (action.method == checklist_store_native::source_capture::METHOD
                    || checklist_store_native_service::native_handoff::WORKER_COMMANDS.contains(&action.method))
                .then_some(Preparation::ProjectWork(project))
            }),
        };
        let stored = Command {
            caller: subject.caller(),
            scope: scope.grant_scope(),
            method: action.method,
            wire_id: mutation.command_id,
            proof: mutation.admission,
            digest: CommandDigest::from_normalized(action.method, Some(project), args)?,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: false,
        };
        self.admission.submit_in_scope(&stored, scope, &policy, apply).await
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
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, AuthError>>
    where
        F: for<'db> FnMut(&'db mut PgConnection) -> CommandFuture<'db> + Send + 'static,
    {
        Box::pin(self.run_project_agent_scoped(access, command, scoped, prepare_work, apply))
    }

    async fn run_project_agent_scoped<F>(
        &self,
        access: &str,
        command: AgentCommand<'_>,
        (subject, scope): (&Subject, Scope<'_>),
        prepare_work: bool,
        mut apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection) -> CommandFuture<'db> + Send + 'static,
    {
        let AgentCommand { project, action, mutation, args } = command;
        let method = action.method;
        validate_args(args)?;
        let policy = Policy {
            service: self,
            access,
            authority: Authority::Agent(Some(action)),
            preparation: project_write_preparation(method, Some(project), prepare_work)?,
        };
        let stored = Command {
            caller: subject.caller(),
            scope,
            method,
            wire_id: mutation.command_id,
            proof: mutation.admission,
            digest: CommandDigest::from_normalized(method, Some(project), args)?,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: method == "epic_delete",
        };
        self.admission.submit(&stored, &policy, async move |db| apply(db).await).await.map_err(AuthError::from)
    }

    pub fn submit_project_agent<'a, F>(
        &'a self,
        access: &'a str,
        command: AgentCommand<'a>,
        prepare_work: bool,
        apply: F,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, AuthError>>
    where
        F: for<'db> FnMut(&'db mut PgConnection) -> CommandFuture<'db> + Send + 'static,
    {
        Box::pin(async move {
            validate_args(command.args)?;
            let (subject, scope) = self.subject_scope(access, Audience::Agent, Some(command.project)).await?;
            self.run_project_agent_scoped(access, command, (&subject, scope), prepare_work, apply).await
        })
    }

    pub async fn agent_receipt(&self, access: &str, project: &str, action: AgentAction, id: &str) -> Result<Receipt, Error> {
        let (subject, observed) = self.agent_command_scope(access, project, action).await?;
        let scope = observed.bind(project, action.method);
        let policy = Policy { service: self, access, authority: Authority::Agent(Some(action)), preparation: None };
        self.admission.command_status_in_scope(subject.caller(), scope, id, &policy).await
    }

    pub(super) async fn agent_command_scope(&self, access: &str, project: &str, action: AgentAction) -> Result<(Subject, AgentScope), AuthError> {
        if let Some(scoped) = self.scoped_agent_command_scope(access, project) {
            return Ok(scoped);
        }
        let (mut tx, installation) = self.primary.begin(Lane::Read).await?;
        let subject = self.check_access(&mut tx, access, Audience::Agent, installation.authority_epoch).await?;
        let scope = agent_scope(&mut tx, &subject, project, action).await?;
        tx.commit().await.map_err(Error::from)?;
        Ok((subject, scope))
    }

    pub async fn with_agent_authority<T, F>(&self, access: &str, project: &str, action: AgentAction, read: F) -> Result<T, Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    {
        let (mut tx, installation) = self.primary.begin(Lane::Snapshot).await?;
        let subject = self.check_access(&mut tx, access, Audience::Agent, installation.authority_epoch).await?;
        let live = locked_project_actions(&mut tx, subject.issuer_id(), project).await?.ok_or(Error::Unauthorized)?;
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
        let (mut tx, installation) = self.primary.begin(Lane::Read).await?;
        let subject = self.check_access(&mut tx, access, audience, installation.authority_epoch).await?;
        let scope = match project {
            Some(id) => Scope::Project { id, grant_generation: project_generation(&mut tx, &subject, id).await? },
            None => Scope::Installation,
        };
        tx.commit().await?;
        Ok((subject, scope))
    }
}
