//! `project_resolve` (CL-637): the caller's project resolution, the same value that
//! `service_info` reports, plus `projects`: the full row of the selected project only,
//! or the compact candidates while no project is selected.

use super::*;
use checklist_store_projects::resolution;

pub(super) async fn project_resolve(
    db: &mut sqlx::PgConnection,
    subject: &Subject,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Value, ReadError> {
    if state.owner || args.get("root_path").is_some() || args.get("workspace_path").is_some() {
        return Err(Error::InvalidInput.into());
    }
    let explicit = match args.get("project_id") {
        None | Some(Value::Null) => None,
        Some(Value::String(project)) => Some(project.as_str()),
        Some(_) => return Err(Error::InvalidInput.into()),
    };
    let resolved = resolution::resolve(db, subject.issuer_id(), explicit).await?;
    let mut result = resolved.value;
    let Some((selected, _)) = resolved.selected else {
        // Clients that read project IDs from `projects` keep them, without details.
        result["projects"] = result["candidates"].clone();
        return Ok(result);
    };
    // The selected project's policy, brief and decisions need this read's own grant there.
    let readable: Vec<(String, i64)> = state
        .grants
        .iter()
        .filter(|(id, _)| *id == selected)
        .cloned()
        .collect();
    result["projects"] = json!(checklist_store_projects::project_list(db, &readable).await?);
    Ok(result)
}
