use super::Command;
use crate::Commands;
use checklist_store_admission::Receipt;
use checklist_store_core::Error;
use checklist_store_owner_service::workspace_files;
use checklist_store_projects::ReadError;

impl Commands {
    pub(super) async fn dispatch_workspace(
        &self,
        input: Command<'_>,
    ) -> Result<Option<Receipt>, ReadError> {
        let Some(&method) = workspace_files::COMMANDS
            .iter()
            .find(|&&name| name == input.method)
        else {
            return Ok(None);
        };
        let mutation = input.mutation();
        let (command, apply) = workspace_files::prepare(
            &self.0.config().origin,
            method,
            input.input.project.as_deref().ok_or(Error::InvalidInput)?,
            &input.input.args,
            (mutation.command_id, mutation.admission, mutation.signature),
        )?;
        self.0
            .config()
            .identity
            .submit_owner_with_work_fence(input.access, command, true, apply)
            .await
            .map(Some)
            .map_err(Into::into)
    }
}
