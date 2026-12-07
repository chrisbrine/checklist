use super::workspace_page::{PageLinks, open_offset};
use super::{WorkspaceCursorKey, WorkspaceSnapshot};
use checklist_domain::identity::identifier_valid;
use checklist_store_core::{AuthError, Error};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::types::Json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceRequestSearch {
    surface: String,
    text: String,
    owner_inbox_status: Option<String>,
    project_id: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
}

#[derive(sqlx::FromRow)]
struct Matches {
    total: i64,
    basis: String,
    rows: Json<Vec<Value>>,
}

pub async fn workspace_request_search(
    snapshot: WorkspaceSnapshot,
    query: &WorkspaceRequestSearch,
    key: &WorkspaceCursorKey,
) -> Result<Value, AuthError> {
    let term = query.text.trim();
    let status = query.owner_inbox_status.as_deref().unwrap_or("open");
    let project = query.project_id.as_deref();
    let limit = query.limit.unwrap_or(50);
    if query.surface != "requests"
        || !matches!(status, "open" | "snoozed" | "answered")
        || term.is_empty()
        || term.len() > 4000
        || term.contains('\0')
        || project.is_some_and(|id| !identifier_valid(id))
        || !(1..=50).contains(&limit)
    {
        return Err(Error::InvalidInput.into());
    }
    if project.is_some_and(|id| !snapshot.projects.iter().any(|allowed| allowed == id)) {
        return Err(Error::Unauthorized.into());
    }
    let scope = key.scope(
        &json!([snapshot.binding, project, status, term]),
        "request_search",
        limit as usize,
    )?;
    let (offset, observed) = open_offset(key, &scope, query.cursor.as_deref())?;
    let mut db = snapshot.db;
    let matches: Matches = sqlx::query_as(concat!(
        include_str!("workspace.sql"),
        include_str!("request_search.sql")
    ))
    .bind(snapshot.projects)
    .bind(status)
    .bind(term)
    .bind(project)
    .bind(offset)
    .bind(limit)
    .fetch_one(&mut *db)
    .await
    .map_err(Error::from)?;
    if observed.is_some_and(|basis| basis != matches.basis) {
        return Err(Error::CursorReset.into());
    }
    let page = PageLinks {
        key,
        scope: &scope,
        basis: &matches.basis,
        limit,
        offset,
    }
    .project("requests", matches.rows.0, matches.total)?;
    db.commit().await.map_err(Error::from)?;
    Ok(
        json!({"owner_inbox":{"version":1,"status":status,"total":matches.total,
        "actionable_count":if status=="open" { matches.total } else { 0 },
        "rows":page["rows"],"has_more":page["has_more"],"next_cursor":page["next_cursor"],
        "previous_cursor":page["previous_cursor"]}}),
    )
}
