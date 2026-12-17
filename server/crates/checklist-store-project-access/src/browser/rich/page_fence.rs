use super::*;
use checklist_store_identity_service::activity::Cursor;

pub(super) struct Fence<'a> {
    pub(super) cursor: Cursor<'a>,
    pub(super) state: Value,
    pub(super) bucket: i64,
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

pub(super) async fn fence<'a>(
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

pub(super) enum PageTags {
    Hit(String),
    Miss(Option<(String, String)>),
}

pub(super) fn prepare_tags(
    scope: &Scope<'_>,
    key: &CursorKey,
    binding: &Value,
    fence: &Fence<'_>,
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
