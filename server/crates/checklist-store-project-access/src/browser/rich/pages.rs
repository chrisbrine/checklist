use super::*;

pub(super) struct Window {
    pub offset: i64,
    pub cursor_bytes: Option<Vec<u8>>,
    pub limit: usize,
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

pub(super) async fn bucket(db: &mut PgConnection) -> Result<i64, Error> {
    Ok(
        sqlx::query_scalar("SELECT extract(epoch from transaction_timestamp())::bigint / 3600")
            .fetch_one(db)
            .await?,
    )
}

async fn cursor<'a>(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    key: &'a CursorKey,
    binding: &Value,
) -> Result<Cursor<'a>, Error> {
    let (fence, epoch, now, read_revision): (i64, i64, i64, String) =
        sqlx::query_as(include_str!("fence.sql"))
            .bind(&scope.ids)
            .bind(event_families(scope.kind))
            .bind(matches!(scope.kind, ReadKind::History | ReadKind::NeedsYou))
            .bind(agent_families(scope.kind))
            .bind(scope.query.get("machine_id").or_else(|| {
                (scope.kind == ReadKind::Received)
                    .then_some(scope.object.as_deref())
                    .flatten()
            }))
            .fetch_one(db)
            .await?;
    let normalized = json!([
        scope.kind,
        scope.project,
        scope.object,
        scope.query.without_cursor(),
        fence,
        epoch,
        read_revision
    ]);
    Cursor::new(key, now, "browser-rich-v1", binding, &normalized)
}

fn event_families(kind: ReadKind) -> &'static [&'static str] {
    use ReadKind::*;
    match kind {
        Tickets => &[
            "task", "ticket", "project", "tag", "status", "epic", "triage", "group", "message",
        ],
        Triages => &["task", "ticket", "triage", "group", "status"],
        Epics => &["task", "ticket", "epic", "group"],
        History => &["task", "ticket", "message", "delivery"],
        NeedsYou => &[
            "task",
            "ticket",
            "request",
            "human_request",
            "media_item",
            "media_round",
        ],
        Attachments => &["task", "ticket", "attachment", "object"],
        Attempts => &["task", "ticket", "attempt"],
        Review => &["task", "ticket", "review", "finding", "manifest"],
        Relations => &["task", "ticket", "relation"],
        _ => &[],
    }
}

fn agent_families(kind: ReadKind) -> &'static [&'static str] {
    match kind {
        ReadKind::Roster => &["computers", "current", "sessions"],
        ReadKind::Agents => &["current", "sessions"],
        ReadKind::Received => &["received"],
        _ => &[],
    }
}

pub(super) async fn read(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    key: &CursorKey,
    binding: &Value,
) -> Result<Value, Error> {
    if scope.kind == ReadKind::Tickets
        && let Some(ids) = scope.query.ticket_ids()
    {
        let window = Window {
            offset: 0,
            cursor_bytes: None,
            limit: ids.len().max(1),
        };
        let rows = tickets::page(db, scope, &window).await?;
        let reply = envelope(scope, &rows, rows.rows.len(), None);
        if json_bytes(&json!({"data":reply}))? > scope.kind.byte_limit(scope.query) {
            return Err(Error::ResultTooLarge);
        }
        return Ok(reply);
    }
    let cursor = cursor(db, scope, key, binding).await?;
    let (offset, cursor_bytes) = if scope.kind == ReadKind::Tickets {
        let bytes = scope
            .query
            .get("cursor")
            .map(|value| cursor.open_payload(value))
            .transpose()?;
        (0, bytes)
    } else {
        let off = scope
            .query
            .get("cursor")
            .map(|value| cursor.open(value))
            .transpose()?
            .unwrap_or(0);
        (off, None)
    };
    let window = Window {
        offset,
        cursor_bytes,
        limit: scope.query.limit(25),
    };
    let rows = select(db, scope, &window).await?;
    page(scope, &window, &cursor, &rows)
}

async fn select(db: &mut PgConnection, scope: &Scope<'_>, window: &Window) -> Result<Rows, Error> {
    use ReadKind::*;
    match scope.kind {
        Tickets => tickets::page(db, scope, window).await,
        Triages | Epics => projects::page(db, scope, window).await,
        Attempts | Review | Relations | Attachments => {
            tickets::section(db, scope, window).await.map(Into::into)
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
) -> Result<Value, Error> {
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
    Ok(envelope(scope, rows, count, next))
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
