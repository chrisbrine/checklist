mod workspace;

use super::{super::Registry, input::is_communication};
use super::{
    COMPATIBILITY_COMMANDS, Input, PROJECT_COMMANDS, admission_refusal, agent_actions, media_error,
};
use checklist_api::{native_handoff, source_capture};
use checklist_store_admission::Receipt;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{
    AgentAction, AgentCommand, CompatibilityRequest, Mutation,
};
use serde_json::json;

#[derive(Clone, Copy)]
struct Command<'a> {
    access: &'a str,
    method: &'a str,
    input: &'a Input,
    mutation: &'a Mutation<'a>,
}

impl<'a> Command<'a> {
    fn mutation(self) -> Mutation<'a> {
        let Mutation {
            command_id,
            admission,
            signature,
        } = *self.mutation;
        Mutation {
            command_id,
            admission,
            signature,
        }
    }
}

impl Registry {
    pub(in crate::registry) fn dispatch_command<'a>(
        &'a self,
        access: &'a str,
        method: &'a str,
        input: &'a Input,
        mutation: Mutation<'a>,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, ReadError>> {
        Box::pin(async move {
            let command = Command {
                access,
                method,
                input,
                mutation: &mutation,
            };
            if method == "agent_message_send" {
                return self.disabled_assistant_send(command).await;
            }
            if let Some(receipt) = self.dispatch_identity(command).await? {
                return Ok(receipt);
            }
            if let Some(receipt) = self.dispatch_records(command).await? {
                return Ok(receipt);
            }
            if let Some(receipt) = self.dispatch_media(command).await? {
                return Ok(receipt);
            }
            self.dispatch_work(command).await
        })
    }

    async fn disabled_assistant_send(&self, command: Command<'_>) -> Result<Receipt, ReadError> {
        let project = command
            .input
            .project
            .as_deref()
            .ok_or(Error::InvalidInput)?;
        self.0
            .config
            .identity
            .agent_project_action(command.access, project, &agent_actions(command.method))
            .await?;
        let args = &command.input.args;
        if args["recipient_target"].as_str().is_none_or(str::is_empty)
            || args["body"].as_str().is_none_or(str::is_empty)
        {
            return Err(Error::InvalidInput.into());
        }
        // Personal-assistant targets are unavailable while the integration is disabled.
        Err(Error::NotFound.into())
    }

    async fn dispatch_identity(&self, command: Command<'_>) -> Result<Option<Receipt>, ReadError> {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let project = input.project.as_deref();
        let args = &input.args;
        let require_project = || project.ok_or(Error::InvalidInput);
        let identity = &self.0.config.identity;
        if let Some(&method) = COMPATIBILITY_COMMANDS.iter().find(|&&name| name == method) {
            return identity
                .compatibility_write(CompatibilityRequest {
                    access,
                    project: require_project()?,
                    method,
                    actions: &agent_actions(method),
                    args,
                    mutation,
                })
                .await
                .map(Some);
        }
        let receipt = match method {
            "connection_allow" | "connection_revoke" => {
                identity
                    .connection_access(access, method, require_project()?, args, mutation)
                    .await?
            }
            source_capture::METHOD => self.register_source(command, require_project()?).await?,
            checklist_store_agent_service::agents::t3::METHOD => {
                self.0
                    .t3
                    .start(access, require_project()?, args, mutation)
                    .await?
            }
            "backup_attention_dismiss" if project.is_none() => {
                self.0
                    .backups
                    .dismiss_attention(access, args, mutation)
                    .await?
            }
            "backup_attention_dismiss" => return Err(Error::InvalidInput.into()),
            name if name == native_handoff::PREPARE
                || native_handoff::WORKER_COMMANDS.contains(&name) =>
            {
                native_handoff::submit(identity, access, require_project()?, method, args, mutation)
                    .await?
            }
            _ => return self.dispatch_workspace(command).await,
        };
        Ok(Some(receipt))
    }

    async fn register_source(
        &self,
        command: Command<'_>,
        project: &str,
    ) -> Result<Receipt, ReadError> {
        let Command { access, input, .. } = command;
        let mutation = command.mutation();
        let args = &input.args;
        let identity = &self.0.config.identity;
        let registration = match checklist_api::source_capture::Registration::new(
            identity,
            &self.0.config.origin,
            access,
            project,
            args,
            &mutation,
        )
        .await
        {
            Ok(registration) => Some(registration),
            Err(error) if admission_refusal(&error) => None,
            Err(error) => return Err(error),
        };
        Ok(identity
            .submit_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action: checklist_api::source_capture::ACTION,
                    mutation,
                    args,
                },
                registration,
                |db, registration| {
                    Box::pin(async move {
                        registration
                            .as_ref()
                            .ok_or(Error::AdmissionRequired)?
                            .apply(db)
                            .await
                    })
                },
            )
            .await?)
    }

    async fn dispatch_communication(&self, command: Command<'_>) -> Result<Receipt, ReadError> {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let project = input.project.as_deref();
        let require_project = || project.ok_or(Error::InvalidInput);
        let identity = &self.0.config.identity;
        let parsed = checklist_api::communication::decode_command_args(
            method,
            input.communication.as_deref().ok_or(Error::InvalidInput)?,
        )?;
        if access.starts_with("owner.access.") {
            let inspection = self.inspect_answer(command, project).await?;
            return Ok(checklist_api::communication::owner_write_composed(
                identity,
                access,
                project,
                &parsed,
                mutation,
                Some(checklist_api::communication::OwnerReview {
                    store: self.0.config.store.clone(),
                    inspection,
                }),
            )
            .await?);
        }
        let project = require_project()?;
        let actions = agent_actions(method);
        if actions.len() > 1 {
            return self
                .scoped_communication(command, project, &parsed, &actions)
                .await;
        }
        Ok(checklist_api::communication::worker_write_composed(
            identity,
            access,
            project,
            &parsed,
            mutation,
            Some(self.0.config.store.clone()),
        )
        .await?)
    }

    async fn scoped_communication(
        &self,
        command: Command<'_>,
        project: &str,
        parsed: &checklist_api::communication::CommandArgs<'_>,
        actions: &[AgentAction],
    ) -> Result<Receipt, ReadError> {
        let access = command.access;
        let mutation = command.mutation();
        let identity = &self.0.config.identity;
        if mutation.signature.is_some() {
            return Err(Error::InvalidInput.into());
        }
        let store = (command.method != "message_ack").then(|| self.0.config.store.clone());
        Ok(match identity
            .agent_project_action(access, project, actions)
            .await
        {
            Ok(action) => {
                identity
                    .submit_worker_communication(
                        access,
                        AgentCommand {
                            project,
                            action,
                            mutation,
                            args: parsed.normalized(),
                        },
                        store,
                    )
                    .await
            }
            Err(AuthError::Store(Error::Unauthorized)) => {
                checklist_api::communication::worker_write_composed(
                    identity, access, project, parsed, mutation, store,
                )
                .await
            }
            Err(error) => Err(error),
        }?)
    }

    async fn inspect_answer(
        &self,
        command: Command<'_>,
        project: Option<&str>,
    ) -> Result<Option<checklist_store_runtime::identity::ApprovalAttachment>, AuthError> {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let args = &input.args;
        let identity = &self.0.config.identity;
        Ok(
            if method == "human_request_answer"
                && mutation.signature.is_some()
                && matches!(
                    args["response"]
                        .as_str()
                        .or_else(|| args["action"].as_str()),
                    None | Some("answered" | "send")
                )
                && let (Some(project), Some(request), Some(revision), Some(objects)) = (
                    project,
                    args["request_id"].as_str(),
                    args["expected_revision"].as_i64(),
                    self.0.config.objects.as_ref(),
                )
                && let Some(attachment) = match identity
                    .approval_attachment(access, project, request, revision)
                    .await
                {
                    Err(AuthError::Store(Error::Unauthorized)) => None,
                    result => result?,
                }
                && checklist_domain::identity::Digest::from_slice(&attachment.digest)
                    .is_ok_and(|digest| args["target_sha256"] == digest.to_string())
                && objects.media.verify_approval(&attachment).await
            {
                Some(attachment)
            } else {
                None
            },
        )
    }

    async fn dispatch_records(&self, command: Command<'_>) -> Result<Option<Receipt>, ReadError> {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let project = input.project.as_deref();
        let args = &input.args;
        let require_project = || project.ok_or(Error::InvalidInput);
        if let Some(method) = checklist_api::retention_records::command(method, args) {
            return checklist_api::retention_records::submit(
                &self.0.retention,
                access,
                require_project()?,
                method,
                args,
                mutation,
            )
            .await
            .map(Some)
            .map_err(retention_error);
        }
        if is_communication(method) {
            return self.dispatch_communication(command).await.map(Some);
        }
        if let Some(command) = checklist_api::backup_records::OWNER_COMMANDS
            .iter()
            .chain(checklist_api::backup_records::WORKER_COMMANDS)
            .find(|entry| entry.name() == method)
        {
            return Ok(Some(
                checklist_api::backup_records::submit(
                    &self.0.backups,
                    access,
                    project,
                    *command,
                    args,
                    mutation,
                )
                .await?,
            ));
        }
        if let Some(command) = checklist_api::project_transfer::OWNER_COMMANDS
            .iter()
            .find(|entry| entry.name() == method)
        {
            return Ok(Some(
                checklist_api::project_transfer::submit(
                    &self.0.transfer,
                    access,
                    require_project()?,
                    *command,
                    args,
                    mutation,
                )
                .await?,
            ));
        }
        Ok(None)
    }

    async fn dispatch_media(&self, command: Command<'_>) -> Result<Option<Receipt>, ReadError> {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let args = &input.args;
        let require_project = || input.project.as_deref().ok_or(Error::InvalidInput);
        let identity = &self.0.config.identity;
        if let Some(command) = checklist_store_media_authoring::METHODS
            .iter()
            .find(|m| !m.read() && m.name() == method)
        {
            return identity
                .write_media(access, *command, require_project()?, args, mutation)
                .await
                .map(Some)
                .map_err(media_error);
        }
        if let Some(command) = checklist_store_media_intake::METHODS
            .iter()
            .find(|m| m.name() == method && m.name() != "media_intake_get")
        {
            return self
                .0
                .intake
                .write(access, *command, require_project()?, args, mutation)
                .await
                .map(Some)
                .map_err(media_error);
        }
        if let Some(command) = checklist_store_media_decisions::METHODS
            .iter()
            .find(|m| !m.read() && m.name() == method)
        {
            return self
                .0
                .decisions
                .write(access, *command, require_project()?, args, mutation)
                .await
                .map(Some)
                .map_err(media_error);
        }
        Ok(None)
    }

    async fn dispatch_work(&self, command: Command<'_>) -> Result<Receipt, ReadError> {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let project = input.project.as_deref();
        let args = &input.args;
        let require_project = || project.ok_or(Error::InvalidInput);
        let identity = &self.0.config.identity;
        if method == "work_health_respond" {
            let task = args["task_id"].as_str().ok_or(Error::InvalidInput)?;
            return Ok(checklist_api::activity::submit_registry_health(
                identity,
                access,
                require_project()?,
                task,
                args,
                mutation,
            )
            .await?);
        }
        if let Some(command) = PROJECT_COMMANDS
            .iter()
            .copied()
            .find(|name| *name == method)
            && command != "group_membership"
        {
            if (command == "project_create") == project.is_some() {
                return Err(Error::InvalidInput.into());
            }
            return Ok(identity
                .write_project_resource(access, command, project, args, mutation)
                .await?);
        }
        if let Some(command) = checklist_store_runtime::production::workflow_method(method) {
            if command == "review_evidence_add" {
                let objects = self.0.config.objects.as_ref().ok_or(Error::Fenced)?;
                return identity
                    .write_review_report(
                        access,
                        require_project()?,
                        args,
                        mutation,
                        objects.objects.clone(),
                    )
                    .await;
            }
            return identity
                .write_workflow(access, require_project()?, command, args, mutation)
                .await;
        }
        Err(Error::NotFound.into())
    }
}

fn retention_error(error: checklist_store_runtime::retention_records::RetentionError) -> ReadError {
    match error {
        checklist_store_runtime::retention_records::RetentionError::Auth(error) => {
            ReadError::Auth(error)
        }
        checklist_store_runtime::retention_records::RetentionError::Store(error) => {
            ReadError::Rule(error.code(), json!({}))
        }
    }
}
