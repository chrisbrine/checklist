use crate::{MediaReply, MediaScope, clip_chars, fence::PreparedRead};
use checklist_domain::protocol::dto::MediaType;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct TypeRow {
    id: String,
    project_id: String,
    revision: String,
    title: String,
    state: String,
    enabled: bool,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    prep: &PreparedRead<'_>,
    (offset, limit): (usize, usize),
) -> Result<MediaReply, Error> {
    let rows: Vec<TypeRow> = sqlx::query_as(include_str!("sql/types_page.sql"))
        .bind(scope.project)
        .bind((limit + 1) as i64)
        .bind(offset as i64)
        .fetch_all(&mut *db)
        .await?;
    let encoded: Vec<Value> = rows
        .into_iter()
        .map(to_wire)
        .collect::<Result<Vec<_>, _>>()?;
    prep.finish_page(scope, (offset, limit), &encoded, &json!({}))
}

fn to_wire(row: TypeRow) -> Result<Value, Error> {
    let dto = MediaType {
        id: row.id,
        project_id: row.project_id,
        revision: row.revision,
        title: clip_chars(&row.title, 512),
        enabled: row.enabled && row.state == "adopted",
        state: row.state,
    };
    serde_json::to_value(dto).map_err(|_| Error::Conflict)
}
