use crate::SelectionAudience;
use checklist_domain::{
    identity::identifier_valid,
    protocol::{OVERVIEW_SURFACES as WIRE_SURFACES, overview_surface_valid, since_valid},
};
use checklist_store_core::Error;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, types::Json};

pub const OVERVIEW_SQL: &str = include_str!("overview.sql");
pub const OVERVIEW_SURFACES: [(&str, i64); 8] = [
    (WIRE_SURFACES[0].0, WIRE_SURFACES[0].1 as i64),
    (WIRE_SURFACES[1].0, WIRE_SURFACES[1].1 as i64),
    (WIRE_SURFACES[2].0, WIRE_SURFACES[2].1 as i64),
    (WIRE_SURFACES[3].0, WIRE_SURFACES[3].1 as i64),
    (WIRE_SURFACES[4].0, WIRE_SURFACES[4].1 as i64),
    (WIRE_SURFACES[5].0, WIRE_SURFACES[5].1 as i64),
    (WIRE_SURFACES[6].0, WIRE_SURFACES[6].1 as i64),
    (WIRE_SURFACES[7].0, WIRE_SURFACES[7].1 as i64),
];

#[derive(sqlx::FromRow)]
pub struct OverviewGroupRow {
    pub surface: String,
    pub limit: i64,
    pub total: i64,
    pub basis: String,
    pub rows: Json<Vec<Value>>,
}

pub fn overview_surface(surface: &str) -> bool {
    overview_surface_valid(surface)
}

fn validate_surface_query(
    surface: &str,
    project_id: Option<&str>,
    cursor: Option<&str>,
    limit: Option<i64>,
    since: Option<&str>,
) -> Result<(), Error> {
    let all = surface == "overview";
    let bad_window = (all && (limit.is_some() || cursor.is_some()))
        || limit.is_some_and(|n| !(1..=50).contains(&n));
    let bad_since = (surface == "completed_since" && since.is_none())
        || (!all && surface != "completed_since" && since.is_some());
    if !overview_surface(surface)
        || bad_window
        || bad_since
        || project_id.is_some_and(|id| !identifier_valid(id))
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

pub fn requested_surfaces(
    surface: &str,
    project_id: Option<&str>,
    cursor: Option<&str>,
    limit: Option<i64>,
    since: Option<&str>,
) -> Result<Map<String, Value>, Error> {
    validate_surface_query(surface, project_id, cursor, limit, since)?;
    let all = surface == "overview";
    Ok(OVERVIEW_SURFACES
        .into_iter()
        .filter(|(kind, _)| {
            (all || *kind == surface) && (*kind != "completed_since" || since.is_some())
        })
        .map(|(kind, default_limit)| (kind.to_owned(), json!(limit.unwrap_or(default_limit))))
        .collect())
}

pub async fn validate_since(db: &mut PgConnection, since: Option<&str>) -> Result<(), Error> {
    let Some(since) = since else { return Ok(()) };
    if !since_valid(since) {
        return Err(Error::InvalidInput);
    }
    let valid =
        sqlx::query_scalar::<_, bool>("SELECT pg_input_is_valid($1,'timestamp with time zone')")
            .bind(since)
            .fetch_one(db)
            .await?;
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

pub async fn scoped_projects(
    db: &mut PgConnection,
    allowed: &[String],
    project: Option<&str>,
    allow_archived: bool,
    audience: SelectionAudience,
) -> Result<Vec<String>, Error> {
    if project.is_some_and(|id| !allowed.iter().any(|candidate| candidate == id)) {
        return Err(Error::Unauthorized);
    }
    let archived_allowed = allow_archived
        && matches!(
            audience,
            SelectionAudience::Owner | SelectionAudience::Browser
        );
    Ok(sqlx::query_scalar(
        "SELECT id::text FROM checklist.projects WHERE id::text=ANY($1::text[])
         AND ($2::text IS NULL OR id=$2) AND (NOT archived OR ($2 IS NOT NULL AND $3)) ORDER BY id",
    )
    .bind(allowed)
    .bind(project)
    .bind(archived_allowed)
    .fetch_all(db)
    .await?)
}
