use super::*;

pub(super) struct Window {
    pub offset: i64,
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
        }
    }
}

struct Fence<'a> {
    cursor: Cursor<'a>,
    state: Value,
    bucket: i64,
}

fn fence_projects<'a>(scope: &'a Scope<'a>) -> Vec<&'a str> {
    if scope.kind != ReadKind::NeedsYou || scope.media_ids.is_empty() {
        return scope.ids.clone();
    }
    let mut ids = scope.ids.clone();
    for id in &scope.media_ids {
        if !ids.contains(id) {
            ids.push(*id);
        }
    }
    ids
}

async fn fence<'a>(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    key: &'a CursorKey,
    binding: &Value,
) -> Result<Fence<'a>, Error> {
    let projects = fence_projects(scope);
    let (cursor_seq, validator_seq, event_count, epoch, now, read_revision): (
        i64,
        i64,
        i64,
        i64,
        i64,
        String,
    ) = sqlx::query_as(include_str!("fence.sql"))
        .bind(&projects)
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
        cursor_seq,
        epoch,
        read_revision
    ]);
    let state = json!([cursor_seq, validator_seq, event_count, epoch, read_revision]);
    Ok(Fence {
        cursor: Cursor::new(key, now, "browser-rich-v1", binding, &normalized)?,
        state,
        bucket: now.div_euclid(3600),
    })
}

fn event_families(kind: ReadKind) -> &'static [&'static str] {
    use ReadKind::*;
    match kind {
        Tickets => &[
            "task", "ticket", "project", "tag", "status", "epic", "triage", "group", "message",
            "attempt", "session", "taxonomy", "import_receipt",
        ],
        Triages => &[
            "task", "ticket", "triage", "group", "status", "tag", "project", "taxonomy", "attempt",
            "session", "import_receipt",
        ],
        Epics => &["task", "ticket", "epic", "group", "project", "status", "import_receipt"],
        History => &[
            "task", "ticket", "message", "delivery", "conversation", "session", "import_receipt",
        ],
        NeedsYou => &[
            "task",
            "ticket",
            "request",
            "human_request",
            "media_item",
            "media_round",
            "media_review_type",
            "media_intake",
            "media_review_context",
            "attachment",
            "object",
            "project",
            "import_receipt",
        ],
        Attachments => &["task", "ticket", "attachment", "object", "import_receipt"],
        Attempts => &["task", "ticket", "attempt", "session", "import_receipt"],
        Review => &[
            "task",
            "ticket",
            "review",
            "finding",
            "manifest",
            "review_request",
            "batch",
            "import_receipt",
        ],
        Relations => &["task", "ticket", "relation", "project", "import_receipt"],
        Roster | Agents => &["session", "machine", "project"],
        Received => &["task", "ticket", "message", "delivery", "session", "import_receipt"],
        _ => &[],
    }
}

fn agent_families(kind: ReadKind) -> &'static [&'static str] {
    match kind {
        ReadKind::Roster => &["computers", "current", "sessions"],
        ReadKind::Agents => &["current", "sessions"],
        ReadKind::Received => &["received", "sessions"],
        ReadKind::Tickets | ReadKind::Triages | ReadKind::Attempts | ReadKind::History => {
            &["sessions"]
        }
        _ => &[],
    }
}

enum PageTags {
    Hit(String),
    Miss(Option<(String, String)>),
}

fn prepare_tags(
    scope: &Scope<'_>,
    key: &CursorKey,
    binding: &Value,
    fence: &Fence,
    validator: Option<&str>,
) -> Result<PageTags, Error> {
    if !scope.kind.cacheable(scope.query) {
        return Ok(PageTags::Miss(None));
    }
    let selector = scope.selector();
    let plain = validator::validator_tag(binding, &selector, &fence.state, None)?;
    let key_fp = key.fingerprint()?;
    let bucketed =
        validator::validator_tag(binding, &selector, &fence.state, Some((fence.bucket, &key_fp)))?;
    if let Some(matched) = validator::match_paged_tag(validator, true, &plain, &bucketed) {
        return Ok(PageTags::Hit(matched.to_owned()));
    }
    Ok(PageTags::Miss(Some((plain, bucketed))))
}

pub(super) async fn read(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    key: &CursorKey,
    binding: &Value,
    validator: Option<&str>,
) -> Result<BrowserResponse, Error> {
    let fence = fence(db, scope, key, binding).await?;
    let offset = scope
        .query
        .get("cursor")
        .map(|value| fence.cursor.open(value))
        .transpose()?
        .unwrap_or(0);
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
        limit: scope.query.limit(25),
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
    let next = (count < rows.rows.len())
        .then(|| cursor.seal_stable(window.offset + count as i64))
        .transpose()?;
    let has_more = next.is_some();
    Ok((envelope(scope, rows, count, next), has_more))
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
    let sample = Some(cursor.seal_stable(window.offset)?);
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
