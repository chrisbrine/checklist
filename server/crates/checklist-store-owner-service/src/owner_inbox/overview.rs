use super::workspace_page::{PageLinks, open_offset};
use super::{WorkspaceCursorKey, WorkspaceSnapshot, scoped_projects};
use checklist_domain::identity::identifier_valid;
use checklist_store_core::{AuthError, Error};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, types::Json};

const SURFACES: [(&str, i64); 8] = [
    ("project_counts", 20),
    ("needs_pickup", 5),
    ("needs_review", 5),
    ("needs_active", 5),
    ("needs_quiet", 5),
    ("needs_recovery", 5),
    ("recent_reviews", 12),
    ("completed_since", 20),
];

pub fn overview_surface(surface: &str) -> bool {
    surface == "overview" || SURFACES.iter().any(|(kind, _)| *kind == surface)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceOverviewQuery {
    surface: String,
    project_id: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
    since: Option<String>,
}

impl WorkspaceOverviewQuery {
    fn requested(&self) -> Result<Map<String, Value>, Error> {
        let all = self.surface == "overview";
        if !overview_surface(&self.surface)
            || all && (self.limit.is_some() || self.cursor.is_some())
            || self.limit.is_some_and(|limit| !(1..=50).contains(&limit))
            || self
                .project_id
                .as_deref()
                .is_some_and(|id| !identifier_valid(id))
            || self.surface == "completed_since" && self.since.is_none()
            || !all && self.surface != "completed_since" && self.since.is_some()
        {
            return Err(Error::InvalidInput);
        }
        Ok(SURFACES
            .into_iter()
            .filter(|(kind, _)| {
                (all || *kind == self.surface)
                    && (*kind != "completed_since" || self.since.is_some())
            })
            .map(|(kind, limit)| (kind.to_owned(), json!(self.limit.unwrap_or(limit))))
            .collect())
    }
}

#[derive(sqlx::FromRow)]
struct Group {
    surface: String,
    limit: i64,
    total: i64,
    basis: String,
    rows: Json<Vec<Value>>,
}

pub async fn workspace_overview(
    snapshot: WorkspaceSnapshot,
    input: &WorkspaceOverviewQuery,
    key: &WorkspaceCursorKey,
) -> Result<Value, AuthError> {
    let requested = input.requested()?;
    let WorkspaceSnapshot {
        mut db,
        projects,
        binding,
        ..
    } = snapshot;
    let project = input.project_id.as_deref();
    let projects = scoped_projects(&mut db, &projects, project, false).await?;
    let since = input.since.as_deref();
    validate_since(&mut db, since).await?;
    let binding = json!([binding, project, projects, since]);
    let limit = requested
        .get(&input.surface)
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let scope = key.scope(&binding, &input.surface, limit as usize)?;
    let (offset, basis) = open_offset(key, &scope, input.cursor.as_deref())?;
    let groups: Vec<Group> = sqlx::query_as(include_str!("overview.sql"))
        .bind(projects)
        .bind(Value::Object(requested))
        .bind(since)
        .bind(offset)
        .fetch_all(&mut *db)
        .await
        .map_err(Error::from)?;
    let page = project_groups(input, key, &binding, groups, offset, basis)?;
    db.commit().await.map_err(Error::from)?;
    Ok(page)
}

async fn validate_since(db: &mut PgConnection, since: Option<&str>) -> Result<(), Error> {
    let Some(since) = since else { return Ok(()) };
    if since.len() > 40 || !since.contains('T') || !since.ends_with('Z') || since.contains('\0') {
        return Err(Error::InvalidInput);
    }
    let valid =
        sqlx::query_scalar::<_, bool>("SELECT pg_input_is_valid($1,'timestamp with time zone')")
            .bind(since)
            .fetch_one(db)
            .await?;
    if !valid {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn project_groups(
    input: &WorkspaceOverviewQuery,
    key: &WorkspaceCursorKey,
    binding: &Value,
    groups: Vec<Group>,
    offset: i64,
    observed_basis: Option<String>,
) -> Result<Value, Error> {
    let mut pages = Map::new();
    for group in groups {
        if observed_basis
            .as_deref()
            .is_some_and(|basis| basis != group.basis)
        {
            return Err(Error::CursorReset);
        }
        let scope = key.scope(binding, &group.surface, group.limit as usize)?;
        let page = PageLinks {
            key,
            scope: &scope,
            basis: &group.basis,
            limit: group.limit,
            offset,
        }
        .project(&group.surface, group.rows.0, group.total)?;
        pages.insert(group.surface, page);
    }
    if input.surface != "overview" {
        return pages.remove(&input.surface).ok_or(Error::Conflict);
    }
    Ok(json!({"workspace_version":1,"surface":"overview","groups":pages}))
}
