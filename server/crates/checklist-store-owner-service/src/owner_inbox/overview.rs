use super::workspace_page::{PageLinks, open_offset};
use super::{WorkspaceCursorKey, WorkspaceSnapshot, scoped_projects};
use checklist_store_core::{AuthError, Error};
pub use checklist_store_workspace_queries::overview_surface;
use checklist_store_workspace_queries::{
    OVERVIEW_SQL, OverviewGroupRow as Group, SelectionAudience, requested_surfaces, validate_since,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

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
        requested_surfaces(
            &self.surface,
            self.project_id.as_deref(),
            self.cursor.as_deref(),
            self.limit,
            self.since.as_deref(),
        )
    }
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
    let projects =
        scoped_projects(&mut db, &projects, project, false, SelectionAudience::Owner).await?;
    let since = input.since.as_deref();
    validate_since(&mut db, since).await?;
    let binding = json!([binding, project, projects, since]);
    let limit = requested
        .get(&input.surface)
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let scope = key.scope(&binding, &input.surface, limit as usize)?;
    let (offset, basis) = open_offset(key, &scope, input.cursor.as_deref())?;
    let groups: Vec<Group> = sqlx::query_as(OVERVIEW_SQL)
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
