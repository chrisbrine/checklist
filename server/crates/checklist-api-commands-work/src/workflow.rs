use crate::Command;
use checklist_api_registry_core::RegistryCore;
use checklist_store_admission::Receipt;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;

pub(crate) async fn dispatch(
    core: &RegistryCore,
    command: Command<'_>,
) -> Result<Option<Receipt>, ReadError> {
    let Some(method) = checklist_store_runtime::production::workflow_method(command.method) else {
        return Ok(None);
    };
    let (access, input) = (command.access, command.input);
    let mutation = command.mutation();
    let project = input.project.as_deref().ok_or(Error::InvalidInput)?;
    let args = &input.args;
    let identity = &core.config().identity;
    if method == "review_evidence_add" {
        let objects = core.config().objects.as_ref().ok_or(Error::Fenced)?;
        return identity
            .write_review_report(access, project, args, mutation, objects.objects.clone())
            .await
            .map(Some);
    }
    let files = input
        .file_scope_proof
        .as_ref()
        .map(|proof| (&core.config().origin, proof));
    identity
        .write_workflow(access, project, method, args, (mutation, files))
        .await
        .map(Some)
}
