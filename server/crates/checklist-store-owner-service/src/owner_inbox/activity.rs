use super::workspace_page::PageLinks;
use super::{WorkspaceCursorKey, WorkspaceSnapshot, scoped_projects};
use checklist_domain::identity::identifier_valid;
use checklist_store_core::{AuthError, Error};
use serde::Deserialize;
use serde_json::{Value, json};

const MAX_ROWS: usize = 50;
const MAX_SEARCH_BYTES: usize = 4000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceActivityQuery {
    surface: String,
    project_id: Option<String>,
    text: Option<String>,
    cursor: Option<String>,
    limit: Option<usize>,
}

impl WorkspaceActivityQuery {
    fn filter(&self) -> Result<(usize, &str), Error> {
        let limit = self.limit.unwrap_or(MAX_ROWS);
        let text = self.text.as_deref().unwrap_or_default().trim();
        if self.surface != "activity"
            || !(1..=MAX_ROWS).contains(&limit)
            || text.len() > MAX_SEARCH_BYTES
            || text.contains('\0')
            || self
                .project_id
                .as_deref()
                .is_some_and(|id| !identifier_valid(id))
        {
            return Err(Error::InvalidInput);
        }
        Ok((limit, text))
    }
}

#[derive(sqlx::FromRow)]
struct Window {
    floor: i64,
    head: i64,
    epoch: i64,
}

#[derive(sqlx::FromRow)]
struct Page {
    total: i64,
    rows: sqlx::types::Json<Vec<Value>>,
}

pub async fn workspace_activity(
    snapshot: WorkspaceSnapshot,
    input: &WorkspaceActivityQuery,
    key: &WorkspaceCursorKey,
) -> Result<Value, AuthError> {
    let (limit, text) = input.filter()?;
    let WorkspaceSnapshot {
        mut db,
        projects,
        binding,
        ..
    } = snapshot;
    let project = input.project_id.as_deref();
    let projects = scoped_projects(&mut db, &projects, project, true).await?;
    let window: Window = sqlx::query_as(
        "SELECT event_floor AS floor,event_head AS head,event_window_epoch AS epoch
         FROM checklist.installation",
    )
    .fetch_one(&mut *db)
    .await
    .map_err(Error::from)?;
    let scope = key.scope(
        &json!([binding, project, text, window.floor, window.epoch, projects]),
        "activity",
        limit,
    )?;
    let (head, offset) = boundary(key, &scope, input.cursor.as_deref(), &window)?;
    let page: Page = sqlx::query_as(include_str!("activity.sql"))
        .bind(&projects)
        .bind(head)
        .bind(text)
        .bind(offset)
        .bind(limit as i64)
        .fetch_one(&mut *db)
        .await
        .map_err(Error::from)?;
    let data = PageLinks {
        key,
        scope: &scope,
        basis: &head.to_string(),
        limit: limit as i64,
        offset,
    }
    .project("activity", page.rows.0, page.total)?;
    db.commit().await.map_err(Error::from)?;
    Ok(data)
}

fn boundary(
    key: &WorkspaceCursorKey,
    scope: &checklist_domain::identity::Digest,
    cursor: Option<&str>,
    window: &Window,
) -> Result<(i64, i64), Error> {
    let Some(cursor) = cursor else {
        return Ok((window.head, 0));
    };
    let observed = key.open(scope, cursor)?;
    let head = observed.snapshot.parse().map_err(|_| Error::CursorReset)?;
    let offset = observed.after.1.parse().map_err(|_| Error::CursorReset)?;
    if !(window.floor..=window.head).contains(&head) || offset < 0 {
        return Err(Error::CursorReset);
    }
    Ok((head, offset))
}
