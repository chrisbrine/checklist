use crate::human_request;
use checklist_api_registry_core::RegistryCore;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

const WORKFLOW_READS: &str = "task_find_related work_impact_preview work_wait_list \
    triage_overview triage_parallel_suggest triage_outcome work_reservations_preview \
    work_handoff_prepare work_submit_prepare work_validate review_context review_prepare \
    review_prepare_assessment review_request_get batch_list batch_get review_batch_inputs";

pub(crate) fn run_with_cursor<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    project: &'a str,
    method: &'static str,
    fields: &'a Value,
) -> BoxFuture<'a, Result<Value, ReadError>> {
    Box::pin(async move {
        let identity = &core.config().identity;
        identity
            .workflow_read_with_cursor(access, Some(project), method, fields, Some(core.cursor()))
            .await
    })
}

pub(crate) fn dispatch<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    method: &'a str,
    args: &'a Value,
) -> BoxFuture<'a, Result<Option<Value>, ReadError>> {
    Box::pin(read_workflow(core, access, method, args))
}

async fn read_workflow(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Option<Value>, ReadError> {
    let project = args["project_id"].as_str();
    let identity = &core.config().identity;
    if method == "human_request_get" {
        return human_request::read_human_request(core, access, args)
            .await
            .map(Some);
    }
    if method == "storage_status" {
        return Ok(Some(core.backups().storage_status(access).await?));
    }
    if matches!(method, "policy_preview" | "session_list") {
        return read_compatibility(core, access, method, args)
            .await
            .map(Some);
    }
    if let Some(name) = ["task_context", "work_resume"]
        .into_iter()
        .find(|n| *n == method)
    {
        return identity
            .workflow_read_with_cursor(access, project, name, args, Some(core.cursor()))
            .await
            .map(Some);
    }
    if let Some(method) = WORKFLOW_READS.split(' ').find(|name| *name == method) {
        return identity
            .workflow_read(access, project, method, args)
            .await
            .map(Some);
    }
    if method == "project_settings_get" {
        let project = project.ok_or(Error::InvalidInput)?;
        let data =
            checklist_store_runtime::owner_settings_slice::read(identity, access, project).await?;
        return data.projection_at(args["revision"].as_i64()).map(Some);
    }
    Ok(None)
}

async fn read_compatibility(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    let project = args["project_id"].as_str();
    let allowed: &[&str] = if method == "policy_preview" {
        &["project_id", "policy", "mode", "expected_revision"]
    } else {
        &["project_id", "task_id", "include_ended", "cursor", "limit"]
    };
    let fields = args.as_object().ok_or(Error::InvalidInput)?;
    if let Some(field) = fields
        .keys()
        .find(|field| !allowed.contains(&field.as_str()))
    {
        return Err(ReadError::Rule("INVALID_INPUT", json!({"field": field})));
    }
    let project = project.ok_or(Error::InvalidInput)?;
    if !checklist_domain::identity::identifier_valid(project) {
        return Err(Error::InvalidInput.into());
    }
    let identity = &core.config().identity;
    if method == "policy_preview" {
        identity.policy_preview(access, project, args).await
    } else {
        identity
            .session_list(access, project, args, core.cursor())
            .await
    }
}
