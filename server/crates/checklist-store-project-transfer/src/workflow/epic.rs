use super::{Bundle, Work};
use checklist_store_projects::{
    Fault,
    keys::{KeyKind, check_ident, raw_str, resolve_opt},
};
use serde_json::Value;
use sqlx::PgConnection;

pub(super) fn check_epic_arg(args: &Value) -> Result<(), Fault> {
    if let Some(epic) = args.get("epic_id") {
        check_ident("epic_id", raw_str("epic_id", epic)?)?;
    }
    Ok(())
}

pub(super) async fn resolve_epic(
    db: &mut PgConnection,
    project: &str,
    epic: Option<&str>,
) -> Result<Option<String>, Fault> {
    resolve_opt(db, project, KeyKind::Epic, "epic_id", epic).await
}

pub(super) async fn validate_commit_epic(
    op: &Work<'_>,
    db: &mut PgConnection,
    row: &Value,
    bundle: &Bundle,
) -> Result<Option<String>, Fault> {
    let epic = resolve_epic(db, op.project, op.epic()).await?;
    op.validate_destination(db, row, bundle, epic.as_deref())
        .await?;
    Ok(epic)
}
