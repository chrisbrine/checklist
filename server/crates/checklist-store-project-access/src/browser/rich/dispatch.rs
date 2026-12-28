use super::{
    pages::{Rows, Window},
    *,
};
use checklist_store_identity_service::activity::Cursor;
use checklist_store_ticket_browser::{PageWindow, groups::GroupRequest, tickets::SectionRequest};
use checklist_store_workspace_overview::{OverviewScope, OverviewSlices};
use checklist_store_workspace_people::{ActivityCursorCodec, PeopleScope, PeopleWindow};
use checklist_store_workspace_queries::SelectionAudience;

pub(super) async fn read_external(
    scope: &Scope<'_>,
    db: &mut PgConnection,
    key: &CursorKey,
    binding: &Value,
    validator: Option<&str>,
) -> Result<Option<BrowserResponse>, Error> {
    if checklist_store_workspace_overview::is_overview_kind(scope.kind) {
        return read_overview(scope, db, &OverviewCursor(key, binding))
            .await
            .map(Some);
    }
    if scope.kind == ReadKind::WorkspaceActivity {
        let codec = ActivityCursor(key, binding);
        let value =
            checklist_store_workspace_people::read_activity(db, &people_scope(scope), &codec)
                .await?;
        return scope.wrap_detail(value, None).map(Some);
    }
    let is_media = checklist_store_media_browser::is_media_kind(scope.kind);
    let is_record = checklist_store_ticket_records::is_record_kind(scope.kind);
    if !is_media && !is_record {
        return Ok(None);
    }
    let project = scope.project()?;
    let (body, etag, not_modified) = if is_media {
        let media = checklist_store_media_browser::MediaScope {
            kind: scope.kind,
            project,
            round: scope.object.as_deref(),
            item: scope.item.as_deref(),
            query: scope.query,
            can_read_tickets: has_cap(scope, project, BrowserCapability::TicketsRead),
        };
        let r = checklist_store_media_browser::read(db, &media, key, binding, validator).await?;
        (r.body, r.etag, r.not_modified)
    } else {
        let rec = checklist_store_ticket_records::RecordScope {
            kind: scope.kind,
            project,
            object: scope.object()?,
            item: scope.item.as_deref(),
            query: scope.query,
            event_families: page_fence::event_families(scope.kind),
            request_access: requests::access(scope),
            can_read_agents: has_cap(scope, project, BrowserCapability::AgentsRead),
            can_read_needs_you: has_cap(scope, project, BrowserCapability::NeedsYouRead),
            can_read_tickets: has_cap(scope, project, BrowserCapability::TicketsRead),
            can_read_detail: has_cap(scope, project, BrowserCapability::TicketDetailRead),
        };
        let r = checklist_store_ticket_records::read(db, &rec, key, binding, validator).await?;
        (r.body, r.etag, r.not_modified)
    };
    Ok(Some(BrowserResponse {
        body: BrowserBody::Json(body),
        etag,
        not_modified,
    }))
}

fn has_cap(scope: &Scope<'_>, project: &str, cap: BrowserCapability) -> bool {
    scope.reader.require(project, cap).is_ok()
}

pub(super) fn require_project_caps(
    reader: &BrowserRead,
    project: &str,
    capability: BrowserCapability,
    kind: ReadKind,
) -> Result<(), Error> {
    reader.require(project, BrowserCapability::ProjectsRead)?;
    reader.require(project, capability)?;
    if kind == ReadKind::TicketRequests {
        reader.require(project, BrowserCapability::NeedsYouRead)?;
    }
    if kind == ReadKind::WorkspaceActivity {
        reader.require(project, BrowserCapability::EventsRead)?;
    }
    Ok(())
}

pub(super) fn store_error(fault: checklist_store_projects::Fault) -> Error {
    match fault {
        checklist_store_projects::Fault::Store(error) => error,
        checklist_store_projects::Fault::Rule("NOT_FOUND", _) => Error::NotFound,
        checklist_store_projects::Fault::Rule(_, _) => Error::InvalidInput,
    }
}

pub(super) async fn select_ticket_browser(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Rows, Error> {
    use ReadKind::*;
    let needs_you = scope.needs_you_projects();
    let rights = scope.reader_rights(&needs_you);
    let bw = window.to_browser();
    match scope.kind {
        Tickets => {
            checklist_store_ticket_browser::tickets::page(db, &scope.ids, scope.query, &bw, rights)
                .await
                .map(Rows::from_browser)
        }
        Triages | Epics => {
            let req = GroupRequest {
                kind: scope.kind,
                project: scope.project()?,
                object: scope.object.as_deref(),
                query: scope.query,
            };
            checklist_store_ticket_browser::groups::page(db, &req, &bw, rights)
                .await
                .map(Rows::from_browser)
        }
        Attempts | Review | Relations | Attachments => {
            let req = SectionRequest {
                kind: scope.kind,
                project: scope.project()?,
                task: scope.object()?,
                query: scope.query,
            };
            checklist_store_ticket_browser::tickets::section(db, &req, &bw, rights)
                .await
                .map(Into::into)
        }
        History => select_history(db, scope, &bw).await,
        _ => Err(Error::InvalidInput),
    }
}

async fn select_history(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    bw: &PageWindow,
) -> Result<Rows, Error> {
    let rows = if scope.query.has("triage_id") {
        checklist_store_ticket_browser::history::triage_history(
            db,
            scope.project()?,
            scope.object()?,
            scope.query,
            bw,
        )
        .await?
    } else {
        checklist_store_ticket_browser::history::ticket_history(
            db,
            scope.project()?,
            scope.object()?,
            scope.query,
            bw,
        )
        .await?
    };
    Ok(rows.into())
}

pub(super) fn audience(scope: &Scope<'_>) -> SelectionAudience {
    if scope.reader.is_owner() {
        SelectionAudience::Owner
    } else {
        SelectionAudience::Browser
    }
}

struct ActivityCursor<'a>(&'a CursorKey, &'a Value);

impl ActivityCursorCodec for ActivityCursor<'_> {
    fn open(&self, query: &Value, now: i64, token: &str) -> Result<Vec<u8>, Error> {
        Cursor::new(self.0, now, "workspace-activity-v1", self.1, query)?.open_payload(token)
    }

    fn seal(&self, query: &Value, now: i64, bytes: &[u8]) -> Result<String, Error> {
        Cursor::new(self.0, now, "workspace-activity-v1", self.1, query)?.seal_payload(bytes)
    }
}

// Both the work projection and its event fence intersect these grants
// with the projects selected by AgentsRead.
pub(super) fn ticket_projects<'a>(scope: &'a Scope<'_>) -> Vec<&'a str> {
    scope
        .reader
        .grants()
        .iter()
        .filter(|g| g.capabilities.contains(&BrowserCapability::TicketsRead))
        .map(|g| g.project_id.as_str())
        .collect()
}

fn people_scope<'a>(scope: &'a Scope<'a>) -> PeopleScope<'a> {
    PeopleScope {
        kind: scope.kind,
        audience: audience(scope),
        project: scope.project.as_deref(),
        session: scope.object.as_deref(),
        ids: &scope.ids,
        ticket_ids: ticket_projects(scope),
        has_grants: !scope.reader.grants().is_empty(),
        query: scope.query,
    }
}

pub(super) async fn read_people(
    scope: &Scope<'_>,
    db: &mut PgConnection,
    w: &Window,
) -> Result<Rows, Error> {
    let scope = people_scope(scope);
    let window = PeopleWindow {
        offset: w.offset,
        limit: w.limit,
    };
    let page =
        checklist_store_workspace_people::page(db, &scope, &window, w.cursor_bytes.as_deref())
            .await?;
    Ok(Rows {
        rows: page.rows,
        keys: page.keys,
        metadata: json!({}),
    })
}

pub(super) async fn prepare_received(
    scope: &Scope<'_>,
    db: &mut PgConnection,
) -> Result<Option<BrowserResponse>, Error> {
    if scope.kind != ReadKind::Received {
        return Ok(None);
    }
    let people = people_scope(scope);
    if let Some(message) = scope.query.get("message_id") {
        let text = checklist_store_workspace_people::message(db, &people, message).await?;
        return Ok(Some(BrowserResponse {
            body: BrowserBody::Text(text),
            etag: None,
            not_modified: false,
        }));
    }
    checklist_store_workspace_people::require_session(db, &people).await?;
    Ok(None)
}

struct OverviewCursor<'a>(&'a CursorKey, &'a Value);

impl checklist_store_workspace_overview::OverviewCursorCodec for OverviewCursor<'_> {
    fn open(&self, query: &Value, now: i64, token: &str) -> Result<Vec<u8>, Error> {
        Cursor::new(self.0, now, "workspace-overview-v1", self.1, query)?.open_payload(token)
    }

    fn seal(&self, query: &Value, now: i64, bytes: &[u8]) -> Result<String, Error> {
        Cursor::new(self.0, now, "workspace-overview-v1", self.1, query)?.seal_payload(bytes)
    }
}

async fn read_overview(
    scope: &Scope<'_>,
    db: &mut PgConnection,
    codec: &OverviewCursor<'_>,
) -> Result<BrowserResponse, Error> {
    let slice = |cap| {
        scope
            .reader
            .grants()
            .iter()
            .filter(|g| {
                g.capabilities.contains(&cap)
                    && match scope.project.as_deref() {
                        Some(id) => id == g.project_id,
                        None => !g.project_archived,
                    }
            })
            .map(|g| g.project_id.as_str())
            .collect::<Vec<_>>()
    };
    let projects = slice(BrowserCapability::ProjectsRead);
    let tickets = slice(BrowserCapability::TicketsRead);
    let ticket_detail = slice(BrowserCapability::TicketDetailRead);
    let requests = slice(BrowserCapability::NeedsYouRead);
    let overview = OverviewScope {
        kind: scope.kind,
        audience: audience(scope),
        project: scope.project.as_deref(),
        query: scope.query,
        slices: OverviewSlices {
            projects: &projects,
            tickets: &tickets,
            ticket_detail: &ticket_detail,
            requests: &requests,
        },
    };
    let value = checklist_store_workspace_overview::read_workspace(db, &overview, codec).await?;
    scope.wrap_detail(value, None)
}

pub(super) fn needs_ticket_resolution(kind: ReadKind) -> bool {
    use ReadKind::*;
    matches!(
        kind,
        Attempts
            | Review
            | Relations
            | Attachments
            | TicketRequests
            | TicketHealth
            | EarlierFiles
            | TicketSources
            | Submissions
            | SubmissionDetail
    )
}
