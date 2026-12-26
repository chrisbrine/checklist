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

struct FencePolicy<'a> {
    agents: Vec<&'a str>,
    notes: Vec<&'a str>,
    events: Vec<&'static str>,
    search: bool,
    page: bool,
    names: bool,
}

fn policy<'a>(scope: &'a Scope<'_>) -> Result<FencePolicy<'a>, Error> {
    use ReadKind::*;
    let page = matches!(
        scope.kind,
        RequestFiles | RequestAnswers | RequestRecipients
    );
    if scope.kind == RequestFiles && !has_detail(scope) {
        return Err(Error::CapabilityForbidden);
    }
    let requests = scope.kind == NeedsYou && !scope.query.has("owner_inbox_kind");
    let search = requests && scope.query.get("text").is_some_and(|v| !v.is_empty());
    let names = search || matches!(scope.kind, RequestAnswers | RequestRecipients);
    let agents = granted(scope, BrowserCapability::AgentsRead, names);
    let notes = granted(scope, BrowserCapability::TicketDetailRead, search || page);
    let mut events = event_families(scope.kind).to_vec();
    if !agents.is_empty() {
        events.push("session");
    }
    if search && !notes.is_empty() {
        events.extend(["message", "conversation"]);
    }
    if requests {
        events.retain(|k| !matches!(*k, "object" | "attachment"));
    }
    Ok(FencePolicy {
        agents,
        notes,
        events,
        search,
        page,
        names,
    })
}

pub(super) async fn fence<'a>(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    key: &'a CursorKey,
    binding: &Value,
) -> Result<Fence<'a>, Error> {
    let projects = fence_projects(scope);
    let policy = policy(scope)?;
    let (cursor_seq, validator_seq, event_count, epoch, now, read_revision): (
        i64,
        i64,
        i64,
        i64,
        i64,
        String,
    ) = sqlx::query_as(FENCE)
        .bind(&projects)
        .bind(policy.events)
        .bind(matches!(scope.kind, ReadKind::History | ReadKind::NeedsYou))
        .bind(if policy.agents.is_empty() {
            agent_families(scope.kind)
        } else {
            &["sessions"]
        })
        .bind(scope.query.get("machine_id").or_else(|| {
            (scope.kind == ReadKind::Received)
                .then_some(scope.object.as_deref())
                .flatten()
        }))
        .bind(policy.page.then_some(scope.object.as_deref()).flatten())
        .bind(scope.reader.is_owner())
        .bind(&policy.agents)
        .bind(&policy.notes)
        .bind(policy.names)
        .bind(policy.search || policy.page)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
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
        Received => &[
            "task",
            "ticket",
            "message",
            "delivery",
            "session",
            "import_receipt",
        ],
        _ => workspace_families(kind),
    }
}

fn workspace_families(kind: ReadKind) -> &'static [&'static str] {
    use ReadKind::*;
    match kind {
        Tickets => &[
            "task",
            "ticket",
            "project",
            "tag",
            "status",
            "epic",
            "triage",
            "group",
            "message",
            "attempt",
            "session",
            "taxonomy",
            "import_receipt",
            "integration",
        ],
        Triages => &[
            "task",
            "ticket",
            "triage",
            "group",
            "status",
            "tag",
            "project",
            "taxonomy",
            "attempt",
            "session",
            "import_receipt",
        ],
        Epics => &[
            "task",
            "ticket",
            "epic",
            "group",
            "project",
            "status",
            "import_receipt",
        ],
        History => &[
            "task",
            "ticket",
            "message",
            "delivery",
            "conversation",
            "session",
            "import_receipt",
        ],
        _ => requests::event_families(kind),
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
    if !scope.kind.cacheable(scope.query)
        || (matches!(
            scope.kind,
            ReadKind::RequestAnswers | ReadKind::RequestRecipients
        ) && !has_detail(scope))
    {
        return Ok(PageTags::Miss(None));
    }
    let selector = scope.selector();
    let plain = validator::validator_tag(binding, &selector, &fence.state, None)?;
    let key_fp = key.fingerprint()?;
    let bucketed = validator::validator_tag(
        binding,
        &selector,
        &fence.state,
        Some((fence.bucket, &key_fp)),
    )?;
    if let Some(matched) = validator::match_paged_tag(validator, true, &plain, &bucketed) {
        return Ok(PageTags::Hit(matched.to_owned()));
    }
    Ok(PageTags::Miss(Some((plain, bucketed))))
}

fn granted<'a>(scope: &'a Scope<'_>, cap: BrowserCapability, enabled: bool) -> Vec<&'a str> {
    scope
        .ids
        .iter()
        .copied()
        .filter(|id| enabled && scope.reader.require(id, cap).is_ok())
        .collect()
}

fn has_detail(scope: &Scope<'_>) -> bool {
    scope.project.as_deref().is_some_and(|p| {
        scope
            .reader
            .require(p, BrowserCapability::TicketDetailRead)
            .is_ok()
    })
}

const FENCE: &str = concat!(
    include_str!("fence.sql"),
    " AND ($6::text IS NULL OR EXISTS (
    SELECT FROM checklist.human_requests r CROSS JOIN (SELECT $7::boolean AS owner) scope
    WHERE r.project_id=ANY($1::text[]) AND r.id=$6 AND ",
    include_str!("../../../../checklist-store-core/src/readable_request.sql"),
    "))"
);
