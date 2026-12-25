//! Agent work-queue, change-feed, work-health, and message-delivery reads.

use checklist_api_registry_core::RegistryCore;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{ActivityAuthority, CommunicationRead};
use serde_json::Value;

pub(crate) async fn read_work_activity(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Option<Value>, ReadError> {
    if let Some(data) = read_agent_feed(core, access, method, args).await? {
        return Ok(Some(data));
    }
    let scoped = || args["project_id"].as_str().ok_or(Error::InvalidInput);
    if method == "work_health_get" {
        let auth = ActivityAuthority::new(core.config().identity.clone(), access)?;
        let task = args["task_id"].as_str().ok_or(Error::InvalidInput)?;
        return Ok(Some(
            checklist_store_runtime::activity::health_get(
                &core.config().store,
                &auth,
                &checklist_store_runtime::production::Health,
                scoped()?,
                task,
            )
            .await?
            .data,
        ));
    }
    if method == "message_delivery_list" {
        return read_message_deliveries(core, access, scoped()?, args)
            .await
            .map(Some);
    }
    Ok(None)
}

async fn read_agent_feed(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Option<Value>, ReadError> {
    if method == "my_work" {
        return Ok(Some(
            core.config()
                .identity
                .my_work_with_cursor(access, args, &core.config().cursor_key, Some(core.cursor()))
                .await?,
        ));
    }
    if method != "changes_list" {
        return Ok(None);
    }
    let auth = ActivityAuthority::new(core.config().identity.clone(), access)?;
    let query = checklist_store_activity_service::activity::ChangesReadQuery {
        project: args["project_id"].as_str(),
        task: args["task_id"].as_str(),
        triage: args["triage_id"].as_str(),
        scope: args["scope"].as_str(),
        cursor: args["cursor"].as_str(),
        start_from: args["start_from"].as_str(),
        limit: args["limit"].as_i64(),
    };
    Ok(Some(
        core.config()
            .store
            .activity_changes_anchored(&auth, core.cursor(), query)
            .await?,
    ))
}

async fn read_message_deliveries(
    core: &RegistryCore,
    access: &str,
    project: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    let query = CommunicationRead::Deliveries {
        project,
        message: args["message_id"].as_str().ok_or(Error::InvalidInput)?,
        task: args["task_id"].as_str(),
        triage: args["triage_id"].as_str(),
    };
    core.communication_json(access, query).await
}
