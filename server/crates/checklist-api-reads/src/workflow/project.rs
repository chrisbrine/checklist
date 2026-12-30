use super::startup_context;
use checklist_api_registry_core::{RegistryCore, validation};
use checklist_store_core::Error;
use checklist_store_projects::{Read, ReadError};
use futures_util::future::BoxFuture;
use serde_json::{Value, json};

pub(crate) fn dispatch<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    method: &'a str,
    args: &'a Value,
) -> BoxFuture<'a, Result<Option<Value>, ReadError>> {
    Box::pin(read_project(core, access, method, args))
}

async fn read_project(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Option<Value>, ReadError> {
    if let Some(value) = read_special_project_method(core, access, method, args).await? {
        return Ok(Some(value));
    }
    let Some(read) = project_resource_read(method, args)? else {
        return Ok(None);
    };
    let query = validation::project_query(method, args);
    Ok(Some(
        core.config()
            .identity
            .read_project_resource(access, read, &query)
            .await?
            .data,
    ))
}

async fn read_special_project_method(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Option<Value>, ReadError> {
    let identity = &core.config().identity;
    let project = args["project_id"].as_str();
    match method {
        "delivery_host_status" => identity.delivery_host_status(access, args).await.map(Some),
        "agent_resolve" => disabled_assistant_resolve(core, access, args)
            .await
            .map(Some),
        "diagnostics_summary" | "source_execution_get" => {
            let static_name = if method == "diagnostics_summary" {
                "diagnostics_summary"
            } else {
                "source_execution_get"
            };
            identity
                .compatibility_read(access, project, static_name, args)
                .await
                .map(Some)
        }
        "project_resolve" => startup_context::read_project_resolve(core, access, args)
            .await
            .map(Some),
        _ => Ok(None),
    }
}

fn project_resource_read<'a>(method: &str, args: &'a Value) -> Result<Option<Read<'a>>, ReadError> {
    let project = args["project_id"].as_str();
    let task_id = args["task_id"].as_str();
    let read = match method {
        "project_list" => Read::Projects,
        "task_list" => Read::Tickets(project),
        "task_get" => validation::ticket_read(project.ok_or(Error::InvalidInput)?, args)?,
        "attachment_list" => Read::Attachments(
            project.ok_or(Error::InvalidInput)?,
            task_id.ok_or(Error::InvalidInput)?,
        ),
        _ => return scoped_project_read(method, project, task_id),
    };
    Ok(Some(read))
}

fn scoped_project_read<'a>(
    method: &str,
    project: Option<&'a str>,
    task_id: Option<&'a str>,
) -> Result<Option<Read<'a>>, ReadError> {
    let Some(read) = (match method {
        "epic_list" => Some(Read::Epics(project.ok_or(Error::InvalidInput)?)),
        "triage_list" => Some(Read::Triages(project.ok_or(Error::InvalidInput)?)),
        "policy_get" => Some(Read::Policy(project.ok_or(Error::InvalidInput)?)),
        "taxonomy_get" => Some(Read::Taxonomy(project.ok_or(Error::InvalidInput)?)),
        "relation_list" => Some(Read::Relations(
            project.ok_or(Error::InvalidInput)?,
            task_id,
        )),
        _ => None,
    }) else {
        return Ok(None);
    };
    Ok(Some(read))
}

async fn disabled_assistant_resolve(
    core: &RegistryCore,
    access: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    use checklist_domain::identity::Permission;
    use checklist_store_runtime::identity::AgentAction;
    let project = args["project_id"].as_str().ok_or(Error::InvalidInput)?;
    if args.get("name").is_some() == args.get("agent_profile_id").is_some() {
        return Err(Error::InvalidInput.into());
    }
    let actions = ["worker"].map(|role| AgentAction {
        method: "agent_resolve",
        capability: "message_send",
        role,
        permission: Permission::Write,
    });
    core.config()
        .identity
        .agent_project_action(access, project, &actions)
        .await?;
    Ok(json!({"state":"not_found","candidates":[]}))
}

#[cfg(test)]
#[test]
fn disabled_assistant_resolve_checks_current_scope_before_empty_result() {
    let source = include_str!("project.rs");
    let body = source
        .split("async fn disabled_assistant_resolve(")
        .nth(1)
        .unwrap()
        .split("#[cfg(test)]")
        .next()
        .unwrap();
    assert!(body.contains("capability: \"message_send\""));
    assert!(body.find("agent_project_action(").unwrap() < body.find("Ok(json!").unwrap());
    assert!(
        body.contains("args.get(\"name\").is_some() == args.get(\"agent_profile_id\").is_some()")
    );
    assert!(!body.contains("INSERT"));
}
