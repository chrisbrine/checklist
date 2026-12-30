use super::{WorkspaceCursorKey, WorkspaceSnapshot, scoped_projects};
use checklist_domain::identity::Digest;
use checklist_store_core::{AuthError, Error};
use checklist_store_workspace_queries::{
    ActivitySlice, ActivitySliceRequest, OwnerActivityCursor, SelectionAudience,
    project_owner_activity_row, read_activity_slice, validate_activity_filter,
};
use serde::Deserialize;
use serde_json::{Value, json};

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
        if self.surface != "activity" {
            return Err(Error::InvalidInput);
        }
        validate_activity_filter(self.project_id.as_deref(), self.text.as_deref(), self.limit)
    }
}

#[derive(sqlx::FromRow)]
struct Window {
    floor: i64,
    head: i64,
    epoch: i64,
}

pub async fn workspace_activity(
    snapshot: WorkspaceSnapshot,
    input: &WorkspaceActivityQuery,
    key: &WorkspaceCursorKey,
) -> Result<Value, AuthError> {
    let (limit, text) = input.filter()?;
    let WorkspaceSnapshot { mut db, projects, binding, .. } = snapshot;
    let project = input.project_id.as_deref();
    let projects = scoped_projects(&mut db, &projects, project, true, SelectionAudience::Owner).await?;
    let window: Window = sqlx::query_as(
        "SELECT event_floor AS floor,event_head AS head,event_window_epoch AS epoch FROM checklist.installation",
    )
    .fetch_one(&mut *db)
    .await
    .map_err(Error::from)?;
    let scope = key.scope(
        &json!([binding, project, text, window.floor, window.epoch, projects]),
        "activity-v2",
        limit,
    )?;
    let cur = open_cursor(key, &scope, input.cursor.as_deref(), &window)?;
    let req = ActivitySliceRequest {
        projects: &projects,
        floor: window.floor,
        head: cur.head,
        text,
        limit,
        owner: true,
        after: cur.after.as_ref(),
        before: cur.before.as_ref(),
        frozen_total: cur.total,
    };
    let slice = read_activity_slice(&mut db, &req).await?;
    if (cur.after.is_some() || cur.before.is_some()) && slice.rows.is_empty() {
        return Err(Error::CursorReset.into());
    }
    let data = build_response(key, &scope, &cur, slice)?;
    db.commit().await.map_err(Error::from)?;
    Ok(data)
}

fn open_cursor(
    key: &WorkspaceCursorKey,
    scope: &Digest,
    cursor: Option<&str>,
    window: &Window,
) -> Result<OwnerActivityCursor, Error> {
    let Some(token) = cursor else {
        return Ok(OwnerActivityCursor::first_page(window.head));
    };
    let observed = key.open(scope, token)?;
    OwnerActivityCursor::decode(
        &observed.snapshot,
        (observed.after.0, &observed.after.1, &observed.after.2),
        window.floor,
        window.head,
    )
}

fn build_response(
    key: &WorkspaceCursorKey,
    scope: &Digest,
    cur: &OwnerActivityCursor,
    slice: ActivitySlice,
) -> Result<Value, Error> {
    let snap = format!("{}:{}", cur.head, slice.total);
    let next_cursor = if slice.has_more {
        let last = slice.rows.last().ok_or(Error::Conflict)?.anchor();
        Some(key.seal(scope, OwnerActivityCursor::encode_next(&last)?, snap.clone())?)
    } else {
        None
    };
    let previous_cursor = if slice.has_prev {
        let first = slice.rows.first().ok_or(Error::Conflict)?.anchor();
        Some(key.seal(scope, OwnerActivityCursor::encode_prev(&first)?, snap)?)
    } else {
        None
    };
    let projected: Vec<Value> = slice.rows.into_iter().map(project_owner_activity_row).collect();
    Ok(json!({
        "workspace_version": 1, "surface": "activity", "total": slice.total, "rows": projected,
        "has_more": next_cursor.is_some(), "next_cursor": next_cursor, "previous_cursor": previous_cursor,
    }))
}
