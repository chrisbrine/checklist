use super::fence_families::{agent_families, push_unique, validator_families};
use super::*;
use checklist_store_identity_service::activity::Cursor;

pub(super) use super::fence_families::event_families;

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
    requests: Vec<&'a str>,
    cursor_events: Vec<&'static str>,
    validator_events: Vec<&'static str>,
    search: bool,
    page: bool,
    names: bool,
    gate_requests: bool,
    work_tickets: Option<Vec<&'a str>>,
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
    let is_requests = scope.kind == NeedsYou && !scope.query.has("owner_inbox_kind");
    let search = is_requests && scope.query.get("text").is_some_and(|v| !v.is_empty());
    let names = search || matches!(scope.kind, RequestAnswers | RequestRecipients | Review);
    let gate_requests = matches!(scope.kind, Tickets | Triages);
    let agents = granted(scope, BrowserCapability::AgentsRead, names);
    let notes = granted(scope, BrowserCapability::TicketDetailRead, search || page);
    let requests = granted(scope, BrowserCapability::NeedsYouRead, gate_requests);
    let (cursor_events, validator_events) = build_event_lists(
        scope.kind,
        !agents.is_empty(),
        search && !notes.is_empty(),
        is_requests,
    );
    Ok(FencePolicy {
        agents,
        notes,
        requests,
        cursor_events,
        validator_events,
        search,
        page,
        names,
        gate_requests,
        work_tickets: (scope.query.get("view") == Some("work"))
            .then(|| dispatch::ticket_projects(scope)),
    })
}

fn build_event_lists(
    kind: ReadKind,
    has_agents: bool,
    search_notes: bool,
    is_requests: bool,
) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut cursor = event_families(kind).to_vec();
    let mut validator = validator_families(kind);
    if has_agents && kind != ReadKind::Review {
        cursor.push("session");
        push_unique(&mut validator, "session");
    }
    if search_notes {
        for fam in ["message", "conversation"] {
            cursor.push(fam);
            push_unique(&mut validator, fam);
        }
    }
    if is_requests {
        cursor.retain(|k| !matches!(*k, "object" | "attachment"));
        validator.retain(|k| !matches!(*k, "object" | "attachment"));
    }
    (cursor, validator)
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
        .bind(&policy.cursor_events)
        .bind(matches!(scope.kind, ReadKind::History | ReadKind::NeedsYou))
        .bind(if policy.agents.is_empty() {
            agent_families(scope.kind)
        } else {
            &["sessions"]
        })
        .bind(agent_selector(scope))
        .bind(policy.page.then_some(scope.object.as_deref()).flatten())
        .bind(scope.reader.is_owner())
        .bind(&policy.agents)
        .bind(&policy.notes)
        .bind(policy.names)
        .bind(policy.search || policy.page)
        .bind(&policy.validator_events)
        .bind(policy.gate_requests)
        .bind(&policy.requests)
        .bind(policy.work_tickets.as_deref())
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
    let cursor_read_rev = (scope.kind != ReadKind::Review).then_some(read_revision.as_str());
    let normalized = json!([
        scope.kind,
        scope.project,
        scope.object,
        scope.query.without_cursor(),
        cursor_seq,
        epoch,
        cursor_read_rev
    ]);
    let state = json!([cursor_seq, validator_seq, event_count, epoch, read_revision]);
    Ok(Fence {
        cursor: Cursor::new(key, now, "browser-rich-v1", binding, &normalized)?,
        state,
        bucket: now.div_euclid(3600),
    })
}

fn agent_selector<'a>(scope: &'a Scope<'_>) -> Option<&'a str> {
    if scope.kind == ReadKind::Received {
        return scope.object.as_deref();
    }
    // Revision selectors are issuers. The work cursor instead binds the
    // computer selector in the normalized query and its projected rows.
    scope
        .query
        .get("machine_id")
        .filter(|_| scope.query.get("view") != Some("work"))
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
        || scope.query.get("view") == Some("work")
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
