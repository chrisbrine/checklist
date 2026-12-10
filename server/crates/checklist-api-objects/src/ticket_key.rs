use checklist_domain::identity::identifier_valid;
use checklist_store_core::Error;
use sqlx::PgConnection;

pub(crate) async fn resolve_ticket_id(
    db: &mut PgConnection,
    project: &str,
    raw: &str,
) -> Result<Result<String, (&'static str, u16)>, Error> {
    if !identifier_valid(raw) {
        return Ok(Err(("INVALID_INPUT", 400)));
    }
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.tickets WHERE project_id=$1 AND (id=$2 OR key=$2) ORDER BY (id=$2) DESC LIMIT 2",
    )
    .bind(project)
    .bind(raw)
    .fetch_all(db)
    .await?;
    if rows.is_empty() {
        return Ok(Err(("NOT_FOUND", 404)));
    }
    if rows.len() > 1 && rows[0] != raw {
        return Ok(Err(("CONFLICT", 409)));
    }
    Ok(Ok(rows[0].clone()))
}
