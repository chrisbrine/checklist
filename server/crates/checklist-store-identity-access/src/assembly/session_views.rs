use checklist_store_activity_service::activity::Cursor;
pub use checklist_store_activity_service::activity::CursorKey;
use checklist_store_core::Error;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::time::{SystemTime, UNIX_EPOCH};

/// One bounded `session_list` page. The sealed cursor binds the caller, scope and page size.
pub struct SessionPage<'a> {
    cursor: Cursor<'a>,
    include_ended: bool,
    after_id: Option<String>,
    limit: usize,
}

fn invalid(field: &str) -> ReadError {
    ReadError::Rule("INVALID_INPUT", json!({"field": field}))
}

impl<'a> SessionPage<'a> {
    pub fn parse(args: &Value, key: &'a CursorKey, caller: &str) -> Result<Self, ReadError> {
        let include_ended = match args.get("include_ended") {
            None => false,
            Some(v) => v.as_bool().ok_or_else(|| invalid("include_ended"))?,
        };
        let limit = match args.get("limit") {
            None => 50,
            Some(v) => v
                .as_u64()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|n| (1..=200).contains(n))
                .ok_or_else(|| invalid("limit"))?,
        };
        let q = json!([
            args.get("project_id"),
            args.get("task_id"),
            include_ended,
            limit
        ]);
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |t| i64::try_from(t.as_secs()).unwrap_or(i64::MAX));
        let cursor = Cursor::new(key, now, "session_list", &json!(caller), &q)?;
        let after_id = args
            .get("cursor")
            .map(|tok| -> Result<String, ReadError> {
                let bytes = cursor.open_payload(tok.as_str().ok_or_else(|| invalid("cursor"))?)?;
                let id: String = serde_json::from_slice(&bytes).map_err(|_| Error::CursorReset)?;
                (!id.is_empty())
                    .then_some(id)
                    .ok_or_else(|| Error::CursorReset.into())
            })
            .transpose()?;
        Ok(Self {
            cursor,
            include_ended,
            after_id,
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
    use checklist_store_projects::keys::{KeyKind, resolve_opt};
    let resolved = resolve_opt(db, project, KeyKind::Task, "task_id", task).await?;
    let lim = i64::try_from(page.limit + 1).map_err(|_| invalid("limit"))?;
    let q = sqlx::query_scalar(include_str!("session_rows.sql"))
        .bind(project)
        .bind(resolved.as_deref())
        .bind(owner)
        .bind(page.include_ended)
        .bind(page.after_id.as_deref())
        .bind(lim);
    Ok(q.fetch_all(db).await?)
}

/// Returns at most one page; one extra row proves that a next page exists.
pub fn session_projection(
    mut rows: Vec<Value>,
    page: &SessionPage<'_>,
) -> Result<Value, ReadError> {
    let mut data = json!({});
    if rows.len() > page.limit {
        rows.truncate(page.limit);
        let id = rows
            .last()
            .and_then(|r| r["id"].as_str())
            .filter(|s| !s.is_empty())
            .ok_or(Error::Conflict)?;
        let bytes = serde_json::to_vec(id).map_err(|_| Error::Conflict)?;
        data["next_cursor"] = json!(page.cursor.seal_payload(&bytes)?);
    }
    data["sessions"] = json!(rows);
    Ok(data)
}

#[cfg(test)]
mod tests;
