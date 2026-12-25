use checklist_api_registry_core::{RegistryCore, media_error};
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;
use serde_json::Value;

pub(crate) fn dispatch<'a>(
    core: &'a RegistryCore,
    access: &'a str,
    method: &'a str,
    args: &'a Value,
) -> BoxFuture<'a, Result<Option<Value>, ReadError>> {
    Box::pin(read_media(core, access, method, args))
}

async fn read_media(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Option<Value>, ReadError> {
    if let Some(method) = checklist_store_media_authoring::METHODS
        .iter()
        .find(|m| m.read() && m.name() == method)
    {
        let (project, fields) = scoped_fields(args)?;
        return Ok(Some(
            core.config()
                .identity
                .read_media(access, *method, project, &fields)
                .await
                .map_err(media_error)?
                .data,
        ));
    }
    if let Some(method) = checklist_store_media_intake::METHODS
        .iter()
        .find(|m| m.name() == method && m.name() == "media_intake_get")
    {
        let (project, fields) = scoped_fields(args)?;
        return Ok(Some(
            core.intake()
                .read(access, *method, project, &fields)
                .await
                .map_err(media_error)?
                .data,
        ));
    }
    if let Some(method) = checklist_store_media_decisions::METHODS
        .iter()
        .find(|m| m.read() && m.name() == method)
    {
        let (project, fields) = scoped_fields(args)?;
        return core
            .decisions()
            .read(access, *method, project, &fields)
            .await
            .map(Some)
            .map_err(media_error);
    }
    Ok(None)
}

fn scoped_fields(args: &Value) -> Result<(&str, Value), Error> {
    let project = args["project_id"].as_str().ok_or(Error::InvalidInput)?;
    let mut fields = args.as_object().ok_or(Error::InvalidInput)?.clone();
    fields.remove("project_id");
    Ok((project, Value::Object(fields)))
}
