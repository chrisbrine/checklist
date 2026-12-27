use super::{pages::{Rows, Window}, *};
use checklist_store_ticket_browser::{
    PageWindow, groups::GroupRequest, tickets::SectionRequest,
};

pub(super) async fn read_external(
    scope: &Scope<'_>,
    db: &mut PgConnection,
    key: &CursorKey,
    binding: &Value,
    validator: Option<&str>,
) -> Result<Option<BrowserResponse>, Error> {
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
        Tickets => checklist_store_ticket_browser::tickets::page(
            db, &scope.ids, scope.query, &bw, rights,
        )
        .await
        .map(Rows::from_browser),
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
