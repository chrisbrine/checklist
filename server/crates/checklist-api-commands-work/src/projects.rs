use crate::Command;
use checklist_api_catalog::PROJECT_COMMANDS;
use checklist_api_registry_core::RegistryCore;
use checklist_store_admission::Receipt;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;

pub(crate) fn dispatch<'a>(
    core: &'a RegistryCore,
    command: Command<'a>,
) -> BoxFuture<'a, Result<Option<Receipt>, ReadError>> {
    Box::pin(async move {
        let (access, method, input) = (command.access, command.method, command.input);
        let mutation = command.mutation();
        let project = input.project.as_deref();
        let args = &input.args;
        let identity = &core.config().identity;
        if method == "work_health_respond" {
            let project = project.ok_or(Error::InvalidInput)?;
            let task = args["task_id"].as_str().ok_or(Error::InvalidInput)?;
            return Ok(Some(
                checklist_api::activity::submit_registry_health(
                    identity, access, project, task, args, mutation,
                )
                .await?,
            ));
        }
        let Some(command) = PROJECT_COMMANDS
            .iter()
            .copied()
            .find(|name| *name == method && *name != "group_membership")
        else {
            return Ok(None);
        };
        if (command == "project_create") == project.is_some() {
            return Err(Error::InvalidInput.into());
        }
        Ok(Some(
            identity
                .write_project_resource(access, command, project, args, mutation)
                .await?,
        ))
    })
}
