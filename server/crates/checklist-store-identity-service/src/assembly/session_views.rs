use checklist_store_activity_service::activity::Cursor;
pub use checklist_store_activity_service::activity::CursorKey;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::{SystemTime, UNIX_EPOCH};

/// One bounded `session_list` page. The sealed cursor binds the caller, scope and page size.
pub struct SessionPage<'a> {
    cursor: Cursor<'a>,
    include_ended: bool,
    offset: i64,
    limit: usize,
}

fn invalid(field: &str) -> ReadError {
    ReadError::Rule("INVALID_INPUT", json!({"field": field}))
}

impl<'a> SessionPage<'a> {
    pub fn parse(args: &Value, key: &'a CursorKey, caller: &str) -> Result<Self, ReadError> {
        let include_ended = match args.get("include_ended") {
            None => false,
            Some(value) => value.as_bool().ok_or_else(|| invalid("include_ended"))?,
        };
        let limit = match args.get("limit") {
            None => 50,
            Some(value) => value
                .as_u64()
                .and_then(|limit| usize::try_from(limit).ok())
                .filter(|limit| (1..=200).contains(limit))
                .ok_or_else(|| invalid("limit"))?,
        };
        let query = json!([
            args.get("project_id"),
            args.get("task_id"),
            include_ended,
            limit
        ]);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| i64::try_from(time.as_secs()).unwrap_or(i64::MAX));
        let cursor = Cursor::new(key, now, "session_list", &json!(caller), &query)?;
        let offset = match args.get("cursor") {
            None => 0,
            Some(token) => cursor.open(token.as_str().ok_or_else(|| invalid("cursor"))?)?,
        };
        Ok(Self {
            cursor,
            include_ended,
            offset,
            limit,
        })
    }
}

pub async fn session_rows(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    owner: bool,
    page: &SessionPage<'_>,
) -> Result<Vec<Value>, ReadError> {
    let resolved = match task {
        Some(raw) => Some(
            checklist_store_projects::keys::resolve_id(
                db,
                project,
                checklist_store_projects::keys::KeyKind::Task,
                "task_id",
                raw,
            )
            .await?,
        ),
        None => None,
    };
    let task = resolved.as_deref();
    let sessions: Vec<Value> = sqlx::query_scalar(include_str!("session_rows.sql"))
        .bind(project)
        .bind(task)
        .bind(owner)
        .bind(page.include_ended)
        .bind(page.offset)
        .bind(i64::try_from(page.limit + 1).map_err(|_| invalid("limit"))?)
        .fetch_all(db)
        .await?;
    Ok(sessions)
}

/// Returns at most one page; one extra row proves that a next page exists.
pub fn session_projection(
    mut sessions: Vec<Value>,
    page: &SessionPage<'_>,
) -> Result<Value, ReadError> {
    let mut data = json!({});
    if sessions.len() > page.limit {
        sessions.truncate(page.limit);
        let next = page.offset + i64::try_from(page.limit).map_err(|_| invalid("limit"))?;
        data["next_cursor"] = json!(page.cursor.seal(next)?);
    }
    data["sessions"] = json!(sessions);
    Ok(data)
}

#[cfg(test)]
mod tests;
