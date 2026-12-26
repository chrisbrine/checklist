mod identity;
mod integrations;
mod media;
mod records;
mod workspace;

use super::Commands;
use checklist_api_registry_core::Input;
use checklist_store_admission::Receipt;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::Mutation;
use futures_util::future::BoxFuture;

#[derive(Clone, Copy)]
pub(super) struct Command<'a> {
    pub(super) access: &'a str,
    pub(super) method: &'a str,
    pub(super) input: &'a Input,
    pub(super) mutation: &'a Mutation<'a>,
}

impl<'a> Command<'a> {
    pub(super) fn mutation(self) -> Mutation<'a> {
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

impl Commands {
    pub(crate) fn dispatch_command<'a>(
        &'a self,
        access: &'a str,
        method: &'a str,
        input: &'a Input,
        mutation: Mutation<'a>,
    ) -> BoxFuture<'a, Result<Receipt, ReadError>> {
        Box::pin(self.run_dispatch_command(access, method, input, mutation))
    }

    async fn run_dispatch_command(
        &self,
        access: &str,
        method: &str,
        input: &Input,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, ReadError> {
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
        if let Some(receipt) = self.dispatch_integrations(command).await? {
            return Ok(receipt);
        }
        Err(Error::NotFound.into())
    }

    async fn disabled_assistant_send(&self, command: Command<'_>) -> Result<Receipt, ReadError> {
        let project = command
            .input
            .project
            .as_deref()
            .ok_or(Error::InvalidInput)?;
        // Personal-assistant integration is disabled (CL-3/CL-22): no action is permitted,
        // so scope validation still runs and every call fails closed without writing.
        self.0
            .config()
            .identity
            .agent_project_action(command.access, project, &[])
            .await?;
        Err(Error::Unauthorized.into())
    }
}
