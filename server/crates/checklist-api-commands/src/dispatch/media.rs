use super::Command;
use crate::Commands;
use checklist_api_registry_core::media_error;
use checklist_store_admission::Receipt;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;

impl Commands {
    pub(super) fn dispatch_media<'a>(
        &'a self,
        command: Command<'a>,
    ) -> BoxFuture<'a, Result<Option<Receipt>, ReadError>> {
        Box::pin(self.run_dispatch_media(command))
    }

    async fn run_dispatch_media(&self, command: Command<'_>) -> Result<Option<Receipt>, ReadError> {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let args = &input.args;
        let require_project = || input.project.as_deref().ok_or(Error::InvalidInput);
        let identity = &self.0.config().identity;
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
                .intake()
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
                .decisions()
                .write(access, *command, require_project()?, args, mutation)
                .await
                .map(Some)
                .map_err(media_error);
        }
        Ok(None)
    }
}
