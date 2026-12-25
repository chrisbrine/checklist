use checklist_api_registry_core::RegistryCore;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::Value;

pub(crate) async fn read_records(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Option<Value>, ReadError> {
    let project = args["project_id"].as_str();
    if let Some(method) = checklist_api::backup_records::OWNER_QUERIES
        .iter()
        .find(|m| m.name() == method)
    {
        return Ok(Some(
            checklist_api::backup_records::read(core.backups(), access, project, *method).await?,
        ));
    }
    if let Some(method) = checklist_api::retention_records::QUERIES
        .iter()
        .find(|m| m.name() == method)
    {
        let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
        fields.remove("project_id");
        return checklist_api::retention_records::read(
            core.retention(),
            access,
            project.ok_or(Error::InvalidInput)?,
            *method,
            &Value::Object(fields),
        )
        .await
        .map(Some)
        .map_err(|error| ReadError::Rule(error.code(), error.details()));
    }
    if method == "import_receipt_get" {
        let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
        fields.remove("project_id");
        return Ok(Some(
            checklist_api::project_transfer::receipt(
                core.transfer(),
                access,
                project.ok_or(Error::InvalidInput)?,
                &Value::Object(fields),
            )
            .await?,
        ));
    }
    Ok(None)
}
