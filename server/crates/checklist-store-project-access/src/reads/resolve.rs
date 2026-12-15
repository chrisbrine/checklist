//! `project_resolve` (CL-637): the caller's project resolution, the same value that
//! `service_info` reports, plus `projects`: the full row of the selected project only,
//! or the compact candidates while no project is selected. Compact `project_list` rows
//! (CL-639) are the same project choices.

use super::*;
use checklist_store_projects::detail::{COMPACT, Detail};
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

/// A project read without a content validator. Compact `project_list` rows need the
/// caller's access routes, which only this module reads.
pub(super) async fn project_read(
    db: &mut sqlx::PgConnection,
    (read, subject): (Read<'_>, &Subject),
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Value, ReadError> {
    let project_list = matches!(read, Read::Projects);
    if project_list && Detail::parse(args.get("detail_level"))? == Detail::Compact {
        return project_choices(db, subject, args, state).await;
    }
    Ok(projects::read(db, read, args, state).await?)
}

/// Compact `project_list` rows (CL-639): the full list's projects, in its order and with its
/// `include_archived` filter, each as the project choice that `project_resolve` lists. An
/// owner reads its granted projects directly, so its route is `owner`.
async fn project_choices(
    db: &mut sqlx::PgConnection,
    subject: &Subject,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Value, ReadError> {
    let full = projects::read(db, Read::Projects, args, state).await?;
    let routes = if state.owner {
        Default::default()
    } else {
        resolution::access_routes(db, subject.issuer_id()).await?
    };
    let rows = full["projects"].as_array().ok_or(Error::Conflict)?;
    let choices = rows
        .iter()
        .map(|row| {
            let access = match row["id"].as_str() {
                _ if state.owner => "owner",
                Some(id) => routes.get(id).copied().ok_or(Error::Conflict)?,
                None => return Err(Error::Conflict),
            };
            Ok(resolution::choice(row, access))
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(json!({"projects": choices, "detail_level": COMPACT}))
}
