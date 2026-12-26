use super::page_fence::{PageTags, fence, prepare_tags};
use super::*;
use checklist_store_identity_service::activity::Cursor;

pub(super) struct Window {
    pub offset: i64,
    pub cursor_bytes: Option<Vec<u8>>,
    pub limit: usize,
}

fn default_limit(kind: ReadKind) -> usize {
    match kind {
        ReadKind::RequestAnswers => 10,
        ReadKind::RequestFiles | ReadKind::RequestRecipients => 50,
        _ => 25,
    }
}

impl Window {
    pub(super) fn fetch(&self) -> i64 {
        self.limit as i64 + 1
    }
}

pub(super) struct Rows {
    pub rows: Vec<Value>,
    pub metadata: Value,
    pub keys: Option<Vec<Vec<u8>>>,
}

pub(super) async fn ticket_rows(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
    sql: impl sqlx::SqlSafeStr,
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(sql)
        .bind(scope.project()?)
        .bind(scope.object()?)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?)
}

impl From<Vec<Value>> for Rows {
    fn from(rows: Vec<Value>) -> Self {
        Self {
            rows,
            metadata: json!({}),
            keys: None,
        }
    }
}

async fn read_ticket_ids(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    ids: &[&str],
) -> Result<BrowserResponse, Error> {
    let window = Window {
        offset: 0,
        cursor_bytes: None,
        limit: ids.len().max(1),
    };
    let rows = tickets::page(db, scope, &window).await?;
    let wrapped = json!({"data": envelope(scope, &rows, rows.rows.len(), None)});
    if json_bytes(&wrapped)? > scope.kind.byte_limit(scope.query) {
        return Err(Error::ResultTooLarge);
    }
    Ok(BrowserResponse {
        body: BrowserBody::Json(wrapped),
        etag: None,
        not_modified: false,
    })
}

fn open_page_cursor(
    scope: &Scope<'_>,
    cursor: &Cursor<'_>,
) -> Result<(i64, Option<Vec<u8>>), Error> {
    if scope.kind == ReadKind::Tickets {
        let bytes = scope
            .query
            .get("cursor")
            .map(|value| cursor.open_payload(value))
            .transpose()?;
        return Ok((0, bytes));
    }
    let off = scope
        .query
        .get("cursor")
        .map(|value| cursor.open(value))
        .transpose()?
        .unwrap_or(0);
    Ok((off, None))
}

pub(super) async fn read(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    key: &CursorKey,
    binding: &Value,
    validator: Option<&str>,
) -> Result<BrowserResponse, Error> {
    if scope.kind == ReadKind::Tickets
        && let Some(ids) = scope.query.ticket_ids()
    {
        return read_ticket_ids(db, scope, &ids).await;
    }
    let fence = fence(db, scope, key, binding).await?;
    let (offset, cursor_bytes) = open_page_cursor(scope, &fence.cursor)?;
    let tags = match prepare_tags(scope, key, binding, &fence, validator)? {
        PageTags::Hit(etag) => {
            return Ok(BrowserResponse {
                body: BrowserBody::Json(Value::Null),
                etag: Some(etag),
                not_modified: true,
            });
        }
        PageTags::Miss(tags) => tags,
    };
    let window = Window {
        offset,
        cursor_bytes,
        limit: scope.query.limit(default_limit(scope.kind)),
    };
    let rows = select(db, scope, &window).await?;
    let (value, has_more) = page(scope, &window, &fence.cursor, &rows)?;
    let wrapped = json!({"data":value});
    if json_bytes(&wrapped)? > scope.kind.byte_limit(scope.query) {
        return Err(Error::ResultTooLarge);
    }
    let etag = tags.map(|(plain, bucketed)| if has_more { bucketed } else { plain });
    Ok(BrowserResponse {
        body: BrowserBody::Json(wrapped),
        etag,
        not_modified: false,
    })
}

async fn select(db: &mut PgConnection, scope: &Scope<'_>, window: &Window) -> Result<Rows, Error> {
    use ReadKind::*;
    match scope.kind {
        Tickets => tickets::page(db, scope, window).await,
        Triages | Epics => projects::page(db, scope, window).await,
        Attempts | Review | Relations | Attachments => {
            tickets::section(db, scope, window).await.map(Into::into)
        }
        RequestAnswers | RequestFiles | RequestRecipients => {
            requests::parts(db, scope, window).await
        }
        NeedsYou => requests::page(db, scope, window).await,
        History => requests::history(db, scope, window).await.map(Into::into),
        Roster | Agents | Received => agents::page(db, scope, window).await.map(Into::into),
        _ => Err(Error::InvalidInput),
    }
}

fn page(
    scope: &Scope<'_>,
    window: &Window,
    cursor: &Cursor<'_>,
    rows: &Rows,
) -> Result<(Value, bool), Error> {
    let count = fitting_rows(scope, window, cursor, rows)?;
    let next = if count < rows.rows.len() {
        match &rows.keys {
            Some(keys) => {
                let last = keys.get(count - 1).ok_or(Error::Conflict)?;
                Some(cursor.seal_stable_payload(last)?)
            }
            None => Some(cursor.seal_stable(window.offset + count as i64)?),
        }
    } else {
        None
    };
    let has_more = next.is_some();
    Ok((envelope(scope, rows, count, next), has_more))
}

fn sample_cursor(
    cursor: &Cursor<'_>,
    window: &Window,
    rows: &Rows,
) -> Result<Option<String>, Error> {
    match &rows.keys {
        Some(keys) => keys
            .iter()
            .take(window.limit)
            .max_by_key(|key| key.len())
            .map(|key| cursor.seal_stable_payload(key))
            .transpose(),
        None => Ok(Some(cursor.seal_stable(window.offset)?)),
    }
}

fn fitting_rows(
    scope: &Scope<'_>,
    window: &Window,
    cursor: &Cursor<'_>,
    rows: &Rows,
) -> Result<usize, Error> {
    let cap = scope.kind.byte_limit(scope.query);
    let full = json_bytes(&json!({"data":envelope(scope, rows, 0, None)}))?;
    if rows.rows.is_empty() {
        return if full <= cap {
            Ok(0)
        } else {
            Err(Error::ResultTooLarge)
        };
    }
    let sample = sample_cursor(cursor, window, rows)?;
    let continued = json_bytes(&json!({"data":envelope(scope, rows, 0, sample)}))?;
    let mut line_bytes = 0;
    let mut fitting = 0;
    for (index, row) in rows.rows.iter().take(window.limit).enumerate() {
        if row.is_null() {
            break;
        }
        line_bytes += json_bytes(row)? + usize::from(index > 0);
        let overhead = if index + 1 < rows.rows.len() {
            continued
        } else {
            full
        };
        if line_bytes + overhead <= cap {
            fitting = index + 1;
        }
    }
    if fitting == 0 {
        Err(Error::ResultTooLarge)
    } else {
        Ok(fitting)
    }
}

fn envelope(scope: &Scope<'_>, rows: &Rows, count: usize, next: Option<String>) -> Value {
    let mut value = rows.metadata.clone();
    let rich_tickets = scope.kind == ReadKind::Tickets;
    value[if rich_tickets { "units" } else { "rows" }] = json!(rows.rows[..count]);
    value["project_id"] = json!(scope.project);
    value["has_more"] = json!(next.is_some());
    value["next_cursor"] = json!(next);
    if rich_tickets {
        json!({"schema_version":1,"tickets_page":value})
    } else {
        value["schema_version"] = json!(1);
        value["parent_id"] = json!(scope.object);
        value
    }
}

pub(super) async fn keyed_batch(
    db: &mut PgConnection,
    keys: &[(&str, &str)],
    sql: String,
    project: impl Fn(Value) -> Result<Value, Error>,
) -> Result<std::collections::HashMap<(String, String), Value>, Error> {
    if keys.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let (projects, ids): (Vec<&str>, Vec<&str>) = keys.iter().copied().unzip();
    let rows: Vec<(String, String, Value)> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(&projects)
        .bind(&ids)
        .fetch_all(db)
        .await?;
    rows.into_iter()
        .map(|(project_id, id, row)| Ok(((project_id, id), project(row)?)))
        .collect()
}
