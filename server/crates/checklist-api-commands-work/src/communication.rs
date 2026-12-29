use crate::Command;
use checklist_api_catalog::agent_actions;
use checklist_api_registry_core::{RegistryCore, is_communication};
use checklist_store_admission::Receipt;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{AgentAction, AgentCommand, ApprovalAttachment};
use futures_util::future::BoxFuture;

pub(crate) fn dispatch<'a>(
    core: &'a RegistryCore,
    command: Command<'a>,
) -> BoxFuture<'a, Result<Option<Receipt>, ReadError>> {
    Box::pin(async move {
        if !is_communication(command.method) {
            return Ok(None);
        }
        dispatch_communication(core, command).await.map(Some)
    })
}

async fn dispatch_communication(
    core: &RegistryCore,
    command: Command<'_>,
) -> Result<Receipt, ReadError> {
    let (access, method, input) = (command.access, command.method, command.input);
    let mutation = command.mutation();
    let project = input.project.as_deref();
    let identity = &core.config().identity;
    let parsed = checklist_api::communication::decode_command_args(
        method,
        input.communication.as_deref().ok_or(Error::InvalidInput)?,
    )?;
    if checklist_store_core::is_owner_token(access) {
        let inspection = inspect_answer(core, command, project).await?;
        return Ok(checklist_api::communication::owner_write_composed(
            identity,
            access,
            project,
            &parsed,
            mutation,
            Some(checklist_api::communication::OwnerReview {
                store: core.config().store.clone(),
                inspection,
            }),
        )
        .await?);
    }
    let project = project.ok_or(Error::InvalidInput)?;
    let actions = agent_actions(method);
    if actions.len() > 1 {
        return scoped_communication(core, command, project, &parsed, &actions).await;
    }
    Ok(checklist_api::communication::worker_write_composed(
        identity,
        access,
        project,
        &parsed,
        mutation,
        Some(core.config().store.clone()),
    )
    .await?)
}

async fn scoped_communication(
    core: &RegistryCore,
    command: Command<'_>,
    project: &str,
    parsed: &checklist_api::communication::CommandArgs<'_>,
    actions: &[AgentAction],
) -> Result<Receipt, ReadError> {
    let access = command.access;
    let mutation = command.mutation();
    let identity = &core.config().identity;
    if mutation.signature.is_some() {
        return Err(Error::InvalidInput.into());
    }
    let store = (command.method != "message_ack").then(|| core.config().store.clone());
    match identity
        .agent_project_action(access, project, actions)
        .await
    {
        Ok(action) => {
            let cmd = AgentCommand {
                project,
                action,
                mutation,
                args: parsed.normalized(),
            };
            Ok(identity
                .submit_worker_communication(access, cmd, store)
                .await?)
        }
        Err(AuthError::Store(Error::Unauthorized)) => {
            Ok(checklist_api::communication::worker_write_composed(
                identity, access, project, parsed, mutation, store,
            )
            .await?)
        }
        Err(error) => Err(error.into()),
    }
}

async fn inspect_answer(
    core: &RegistryCore,
    command: Command<'_>,
    project: Option<&str>,
) -> Result<Option<ApprovalAttachment>, AuthError> {
    let (access, method, input) = (command.access, command.method, command.input);
    let mutation = command.mutation();
    let args = &input.args;
    let action = args["response"]
        .as_str()
        .or_else(|| args["action"].as_str());
    if method != "human_request_answer"
        || mutation.signature.is_none()
        || !matches!(action, None | Some("answered" | "send"))
    {
        return Ok(None);
    }
    let (Some(project), Some(request), Some(revision), Some(objects)) = (
        project,
        args["request_id"].as_str(),
        args["expected_revision"].as_i64(),
        core.config().objects.as_ref(),
    ) else {
        return Ok(None);
    };
    let attachment = match core
        .config()
        .identity
        .approval_attachment(access, project, request, revision)
        .await
    {
        Ok(Some(attachment)) => attachment,
        Ok(None) | Err(AuthError::Store(Error::Unauthorized)) => return Ok(None),
        Err(error) => return Err(error),
    };
    let matches_digest = checklist_domain::identity::Digest::from_slice(&attachment.digest)
        .is_ok_and(|digest| args["target_sha256"] == digest.to_string());
    if matches_digest && objects.media.verify_approval(&attachment).await {
        return Ok(Some(attachment));
    }
    Ok(None)
}
