use super::{CommandResult, Effects, ReadState, project_list, require_current_tag, tickets};
use checklist_store_core::Error;
use checklist_store_projects::{
    Fault,
    keys::{KeyKind, resolve_id},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn read_ticket(
    db: &mut PgConnection,
    p: &str,
    field: &str,
    raw: &str,
) -> CommandResult {
    let id = resolve_id(db, p, KeyKind::Task, field, raw).await?;
    Ok(tickets::get(db, p, &id).await?)
}

pub(super) async fn resolve_and_validate_tag(
    db: &mut PgConnection,
    pid: &str,
    method: &str,
    args: &Value,
    effects: &Effects<'_>,
) -> Result<Value, Fault> {
    let resolved =
        checklist_store_projects::keys::resolve_args_for_method(db, pid, method, args).await?;
    if let Some(validator) = resolved["if_match"].as_str() {
        require_current_tag(db, pid, method, &resolved, validator, effects).await?;
    }
    Ok(resolved)
}

pub(super) async fn read_projects(
    db: &mut PgConnection,
    args: &Value,
    state: &ReadState<'_>,
) -> CommandResult {
    let mut rows = project_list(db, state).await?;
    if args["include_archived"] != true {
        rows.retain(|row| row["archived"] != true);
    }
    Ok(json!({"projects":rows}))
}

pub(super) async fn resolve_projects(
    db: &mut PgConnection,
    args: &Value,
    state: &ReadState<'_>,
) -> CommandResult {
    if state.owner || args.get("root_path").is_some() || args.get("workspace_path").is_some() {
        return Err(Error::InvalidInput.into());
    }
    let mut rows = project_list(db, state).await?;
    if let Some(project) = state.workspace_project {
        rows.retain(|row| row["id"] == project);
    }
    let status = match rows.len() {
        0 => "unregistered",
        1 => "registered",
        _ => "ambiguous",
    };
    Ok(json!({"state":status,"projects":rows}))
}
