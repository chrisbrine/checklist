use checklist_store_core::Error;
use checklist_store_workspace_queries::{OVERVIEW_SQL, OverviewGroupRow};
use serde_json::{Map, Value};
use sqlx::{PgConnection, types::Json};
use std::collections::HashMap;

#[derive(sqlx::FromRow)]
struct ProjectCountsRow {
    total: i64,
    basis: String,
    rows: Json<Vec<Value>>,
}

pub(crate) async fn fetch_project_counts(
    db: &mut PgConnection,
    projects: &[String],
    offset: i64,
    limit: i64,
) -> Result<(i64, String, Vec<Value>), Error> {
    if projects.is_empty() {
        return Ok((0, String::new(), Vec::new()));
    }
    let row: ProjectCountsRow = sqlx::query_as(include_str!("sql/project_counts.sql"))
        .bind(projects)
        .bind(offset)
        .bind(limit)
        .fetch_one(db)
        .await?;
    Ok((row.total, row.basis, row.rows.0))
}

pub(crate) async fn fetch_overview_groups(
    db: &mut PgConnection,
    projects: &[String],
    selection: Map<String, Value>,
    since: Option<&str>,
    offset: i64,
) -> Result<HashMap<String, OverviewGroupRow>, Error> {
    if selection.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<OverviewGroupRow> = sqlx::query_as(OVERVIEW_SQL)
        .bind(projects)
        .bind(Value::Object(selection))
        .bind(since)
        .bind(offset)
        .fetch_all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.surface.clone(), row))
        .collect())
}
