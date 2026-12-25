use super::Command;
use crate::{Commands, retention_error};
use checklist_store_admission::Receipt;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;

impl Commands {
    pub(super) fn dispatch_records<'a>(
        &'a self,
        command: Command<'a>,
    ) -> BoxFuture<'a, Result<Option<Receipt>, ReadError>> {
        Box::pin(self.run_dispatch_records(command))
    }

    async fn run_dispatch_records(
        &self,
        command: Command<'_>,
    ) -> Result<Option<Receipt>, ReadError> {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let project = input.project.as_deref();
        let args = &input.args;
        let require_project = || project.ok_or(Error::InvalidInput);
        if let Some(method) = checklist_api::retention_records::command(method, args) {
            return checklist_api::retention_records::submit(
                self.0.retention(),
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
        if let Some(command) = checklist_api::backup_records::OWNER_COMMANDS
            .iter()
            .chain(checklist_api::backup_records::WORKER_COMMANDS)
            .find(|entry| entry.name() == method)
        {
            return Ok(Some(
                checklist_api::backup_records::submit(
                    self.0.backups(),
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
                    self.0.transfer(),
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
}
