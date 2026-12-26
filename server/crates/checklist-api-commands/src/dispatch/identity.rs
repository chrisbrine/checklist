use super::Command;
use crate::Commands;
use checklist_api::{native_handoff, source_capture};
use checklist_api_catalog::{COMPATIBILITY_COMMANDS, agent_actions};
use checklist_api_registry_core::admission_refusal;
use checklist_store_admission::Receipt;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{AgentCommand, CompatibilityRequest};
use futures_util::future::BoxFuture;

impl Commands {
    pub(super) fn dispatch_identity<'a>(
        &'a self,
        command: Command<'a>,
    ) -> BoxFuture<'a, Result<Option<Receipt>, ReadError>> {
        Box::pin(self.run_dispatch_identity(command))
    }

    async fn run_dispatch_identity(
        &self,
        command: Command<'_>,
    ) -> Result<Option<Receipt>, ReadError> {
        if let Some(receipt) = self.dispatch_compatibility(command).await? {
            return Ok(Some(receipt));
        }
        if let Some(receipt) = self.dispatch_direct_identity(command).await? {
            return Ok(Some(receipt));
        }
        self.dispatch_workspace(command).await
    }

    async fn dispatch_compatibility(
        &self,
        command: Command<'_>,
    ) -> Result<Option<Receipt>, ReadError> {
        let Some(&method) = COMPATIBILITY_COMMANDS
            .iter()
            .find(|&&name| name == command.method)
        else {
            return Ok(None);
        };
        let project = command
            .input
            .project
            .as_deref()
            .ok_or(Error::InvalidInput)?;
        self.0
            .config()
            .identity
            .compatibility_write(CompatibilityRequest {
                access: command.access,
                project,
                method,
                actions: &agent_actions(method),
                args: &command.input.args,
                mutation: command.mutation(),
            })
            .await
            .map(Some)
    }

    async fn dispatch_direct_identity(
        &self,
        command: Command<'_>,
    ) -> Result<Option<Receipt>, ReadError> {
        let project = command.input.project.as_deref();
        if command.method == "backup_attention_dismiss" && project.is_some() {
            return Err(Error::InvalidInput.into());
        }
        if command.method == "backup_attention_dismiss" {
            return self
                .0
                .backups()
                .dismiss_attention(command.access, &command.input.args, command.mutation())
                .await
                .map(Some)
                .map_err(Into::into);
        }
        if is_native_handoff(command.method) {
            let project = project.ok_or(Error::InvalidInput)?;
            return native_handoff::submit(
                &self.0.config().identity,
                command.access,
                project,
                command.method,
                &command.input.args,
                command.mutation(),
            )
            .await
            .map(Some)
            .map_err(Into::into);
        }
        self.dispatch_project_identity(command).await
    }

    async fn dispatch_project_identity(
        &self,
        command: Command<'_>,
    ) -> Result<Option<Receipt>, ReadError> {
        let (access, method, args) = (command.access, command.method, &command.input.args);
        let project = || command.input.project.as_deref().ok_or(Error::InvalidInput);
        let mutation = command.mutation();
        let identity = &self.0.config().identity;
        let receipt = match method {
            "connection_allow" | "connection_revoke" => {
                identity
                    .connection_access(access, method, project()?, args, mutation)
                    .await?
            }
            source_capture::METHOD => self.register_source(command, project()?).await?,
            checklist_store_agent_service::agents::t3::METHOD => {
                self.0
                    .t3()
                    .start(access, project()?, args, mutation)
                    .await?
            }
            _ => return Ok(None),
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
        let identity = &self.0.config().identity;
        let registration = match source_capture::Registration::new(
            identity,
            &self.0.config().origin,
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
        let agent = AgentCommand {
            project,
            action: source_capture::ACTION,
            mutation,
            args,
        };
        submit_source_registration(identity, access, agent, registration).await
    }
}

fn is_native_handoff(method: &str) -> bool {
    method == native_handoff::PREPARE || native_handoff::WORKER_COMMANDS.contains(&method)
}

async fn submit_source_registration(
    identity: &checklist_store_runtime::identity::IdentityService,
    access: &str,
    agent: AgentCommand<'_>,
    registration: Option<source_capture::Registration>,
) -> Result<Receipt, ReadError> {
    Ok(identity
        .submit_agent_boxed(access, agent, registration, |db, registration| {
            Box::pin(async move {
                registration
                    .as_ref()
                    .ok_or(Error::AdmissionRequired)?
                    .apply(db)
                    .await
            })
        })
        .await?)
}
