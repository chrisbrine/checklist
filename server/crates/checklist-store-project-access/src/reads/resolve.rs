//! `project_resolve` (CL-637): the caller's project resolution, the same value that
//! `service_info` reports, plus `projects`: the full row of the selected project only,
//! or the compact candidates while no project is selected. Compact `project_list` rows
//! (CL-639) are the same project choices.

use super::*;
use checklist_store_projects::detail::{COMPACT, Detail};
use checklist_store_projects::resolution::{self, Resolution, SessionProjectAccess};
use std::collections::HashSet;

pub(super) fn explicit_project(args: &Value) -> Result<Option<&str>, Error> {
    if args.get("root_path").is_some() || args.get("workspace_path").is_some() {
        return Err(Error::InvalidInput);
    }
    match args.get("project_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(project)) => Ok(Some(project.as_str())),
        Some(_) => Err(Error::InvalidInput),
    }
}

pub(super) fn is_compact_projects(read: Read<'_>, args: &Value) -> Result<bool, ReadError> {
    Ok(matches!(read, Read::Projects) && Detail::parse(args.get("detail_level"))? == Detail::Compact)
}

pub(super) async fn project_resolve(
    db: &mut sqlx::PgConnection,
    resolved: Option<&Resolution>,
    state: &ReadState<'_>,
) -> Result<Value, ReadError> {
    let resolved = resolved
        .filter(|_| !state.owner)
        .ok_or(Error::InvalidInput)?;
    let mut result = resolved.value.clone();
    let Some((selected, _)) = &resolved.selected else {
        // Clients that read project IDs from `projects` keep them, without details.
        result["projects"] = result["candidates"].clone();
        return Ok(result);
    };
    // The selected project's policy, brief and decisions need this read's own grant there.
    let readable: Vec<(String, i64)> = state
        .grants
        .iter()
        .filter(|(id, _)| id == selected)
        .cloned()
        .collect();
    result["projects"] = json!(checklist_store_projects::project_list(db, &readable).await?);
    Ok(result)
}

/// A project read without a content validator. Compact `project_list` rows reuse
/// the caller's preloaded `broker_project_access` rows when available.
pub(super) async fn project_read(
    db: &mut sqlx::PgConnection,
    (read, preloaded): (Read<'_>, Option<&SessionProjectAccess>),
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Value, ReadError> {
    if is_compact_projects(read, args)? {
        if let Some(loaded) = preloaded {
            return Ok(agent_project_choices(loaded, args, state));
        }
        return owner_project_choices(db, args, state).await;
    }
    Ok(projects::read(db, read, args, state).await?)
}

fn agent_project_choices(
    loaded: &SessionProjectAccess,
    args: &Value,
    state: &ReadState<'_>,
) -> Value {
    let include_archived = args["include_archived"] == true;
    let allowed: HashSet<&str> = state.grants.iter().map(|(id, _)| id.as_str()).collect();
    let choices: Vec<_> = loaded
        .compact
        .iter()
        .filter(|row| allowed.contains(row.id.as_str()) && (include_archived || !row.archived))
        .map(|row| row.choice.clone())
        .collect();
    json!({"projects": choices, "detail_level": COMPACT})
}

/// Compact `project_list` rows (CL-639) for an owner, whose route is `owner`.
async fn owner_project_choices(
    db: &mut sqlx::PgConnection,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<Value, ReadError> {
    let full = projects::read(db, Read::Projects, args, state).await?;
    let rows = full["projects"].as_array().ok_or(Error::Conflict)?;
    let choices: Vec<_> = rows
        .iter()
        .map(|row| resolution::choice(row, "owner"))
        .collect();
    Ok(json!({"projects": choices, "detail_level": COMPACT}))
}
