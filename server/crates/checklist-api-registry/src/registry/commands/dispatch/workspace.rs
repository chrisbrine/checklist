use super::{Command, Error, ReadError, Receipt, Registry};
use checklist_store_owner_service::workspace_files;

impl Registry {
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
            &self.0.config.origin,
            method,
            input.input.project.as_deref().ok_or(Error::InvalidInput)?,
            &input.input.args,
            (mutation.command_id, mutation.admission, mutation.signature),
        )?;
        self.0
            .config
            .identity
            .submit_owner_with_work_fence(input.access, command, true, apply)
            .await
            .map(Some)
            .map_err(Into::into)
    }
}
