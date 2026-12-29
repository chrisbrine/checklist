use super::{CommandResult, Effects, ReadState, project_list, require_current_tag};
use checklist_store_core::Error;
use checklist_store_projects::{Fault, keys::check_ident};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn read_ticket(db: &mut PgConnection, p: &str, field: &str, raw: &str) -> CommandResult {
    check_ident(field, raw)?;
    let ticket = match checklist_store_tickets::task_ref(db, p, raw).await {
        Ok(value) => value,
        Err(Error::NotFound) => return Err(Fault::Rule("NOT_FOUND", json!({"field": field}))),
        Err(Error::Conflict) => return Err(Fault::Rule("CONFLICT", json!({"field": field}))),
        Err(error) => return Err(error.into()),
    };
    Ok(checklist_store_tickets::projection(db, p, ticket).await?)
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
