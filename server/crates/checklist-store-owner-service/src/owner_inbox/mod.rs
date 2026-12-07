//! Owner-only Needs You projections. The production registry owns composition.

mod activity;
mod admission;
mod overview;
mod request_search;
mod ticket_history;
mod workspace_page;

pub use activity::{WorkspaceActivityQuery, workspace_activity};
pub use admission::{WorkspaceAdmissionQuery, workspace_admission};
pub use overview::{WorkspaceOverviewQuery, overview_surface, workspace_overview};
pub use request_search::{WorkspaceRequestSearch, workspace_request_search};
pub use ticket_history::{TicketHistory, extend_ticket_history};

use checklist_store_owner::inbox_cursor as cursor;

pub use checklist_store_owner::request_detail::{
    request_detail, request_detail_from_row, validate_form, validate_form_from_row,
    validate_review_answer,
};
pub use cursor::WorkspaceCursorKey;

use checklist_domain::identity::{Audience, Digest, identifier_valid};
use checklist_store_activity_service::activity::{
    ActivityRequest, ActivitySubject, AuthorizeActivity,
};
use checklist_store_core::{AuthError, Error, Identity, Lane, Primary};
use checklist_store_media_authoring as media;
use checklist_store_projects::ReadError;
use checklist_store_review_mutations::review::{
    Archives, DirectionProof, owner_context_with_archives, owner_direction_cursor,
    prepare_review_reply,
};
use ring::digest::{Context, SHA256};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction, types::Json};

pub enum WorkspaceRead<'a> {
    Requests(&'a WorkspaceQuery),
    RequestSearch(&'a WorkspaceRequestSearch),
    Activity(&'a WorkspaceActivityQuery),
    Admission(&'a WorkspaceAdmissionQuery),
    Overview(&'a WorkspaceOverviewQuery),
}

impl<'a> From<&'a WorkspaceQuery> for WorkspaceRead<'a> {
    fn from(query: &'a WorkspaceQuery) -> Self {
        Self::Requests(query)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceQuery {
    pub surface: String,
    pub owner_inbox_status: Option<String>,
    pub owner_inbox_kind: Option<String>,
    pub owner_inbox_id: Option<String>,
    pub owner_inbox_project_id: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

impl WorkspaceQuery {
    fn status(&self) -> Result<&str, Error> {
        if self.surface != "requests" || !(1..=50).contains(&self.limit.unwrap_or(50)) {
            return Err(Error::InvalidInput);
        }
        let status = match self.owner_inbox_status.as_deref() {
            None => "legacy",
            Some(status @ ("open" | "snoozed" | "answered")) => status,
            _ => return Err(Error::InvalidInput),
        };
        let selected = self.owner_inbox_kind.is_some()
            || self.owner_inbox_id.is_some()
            || self.owner_inbox_project_id.is_some();
        if selected
            && (status != "open"
                || self.owner_inbox_kind.as_deref() != Some("approval")
                || self
                    .owner_inbox_id
                    .as_deref()
                    .is_none_or(|id| !identifier_valid(id))
                || self
                    .owner_inbox_project_id
                    .as_deref()
                    .is_some_and(|id| !identifier_valid(id))
                || self.cursor.is_some())
        {
            return Err(Error::InvalidInput);
        }
        Ok(status)
    }
}

#[derive(sqlx::FromRow)]
struct Row {
    kind: i32,
    project: String,
    id: String,
    row: Json<Value>,
    revisions: Json<Value>,
}

type PageRow = (i32, String, String, Value);

#[derive(sqlx::FromRow)]
struct WorkspacePage {
    actionable: i64,
    total: i64,
    digest: Vec<u8>,
    manifests_valid: bool,
    rows: Json<Vec<PageRow>>,
}

pub async fn workspace(
    snapshot: WorkspaceSnapshot,
    input: &WorkspaceQuery,
    cursors: &WorkspaceCursorKey,
) -> Result<Value, AuthError> {
    let status = input.status()?;
    let WorkspaceSnapshot {
        mut db,
        projects,
        binding,
        ..
    } = snapshot;
    let projects: Vec<&str> = projects.iter().map(String::as_str).collect();
    if let Some(project) = &input.owner_inbox_project_id
        && !projects.contains(&project.as_str())
    {
        return Err(Error::Unauthorized.into());
    }
    if input.owner_inbox_id.is_some() {
        // The existing enrollment rows represent approvals already signed by
        // the owner. No trusted pending key/grant request producer exists.
        return Err(Error::NotFound.into());
    }
    let limit = input.limit.unwrap_or(50);
    let scope = cursors.scope(&binding, status, limit)?;
    let boundary = input
        .cursor
        .as_ref()
        .map(|token| cursors.open(&scope, token))
        .transpose()?;
    let first = (-1, String::new(), String::new());
    let after = boundary.as_ref().map_or(&first, |page| &page.after);
    let (page, snapshot) = read_page(
        &mut db,
        PageRequest {
            projects: &projects,
            status,
            after,
            limit,
        },
    )
    .await?;
    let (output, has_more, last) = project_rows(page.rows.0, limit);
    if boundary.is_some_and(|page| page.snapshot != snapshot || output.is_empty()) {
        return Err(Error::CursorReset.into());
    }
    let next = if has_more {
        Some(cursors.seal(&scope, last.ok_or(Error::Conflict)?, snapshot)?)
    } else {
        None
    };
    db.commit().await.map_err(Error::from)?;
    Ok(if status == "legacy" {
        json!({"workspace_version":1,"surface":"requests","total":page.total,"needs_you_count":page.actionable,
            "rows":output,"has_more":next.is_some(),"next_cursor":next})
    } else {
        json!({"owner_inbox":{"version":1,"status":status,"actionable_count":page.actionable,
            "rows":output,"has_more":next.is_some(),"next_cursor":next}})
    })
}

// Retained drafts whose type changed, or whose indexed readiness is absent,
// still use the canonical evaluator. Only these rows need a Rust read pass.
async fn append_retained_drafts(
    db: &mut PgConnection,
    request: PageRequest<'_>,
    page: &mut WorkspacePage,
    digest: &mut Context,
) -> Result<(), Error> {
    let PageRequest {
        projects, status, ..
    } = request;
    let mut position = (-1, String::new(), String::new());
    let mut selected = 0;
    loop {
        let rows = sqlx::query_as::<_, Row>(concat!(
            include_str!("workspace.sql"),
            "SELECT kind,project,id,row,revisions FROM drafts
             WHERE check_draft AND (kind,project COLLATE \"C\",id COLLATE \"C\")>($3,$4,$5)
             ORDER BY kind,project COLLATE \"C\",id COLLATE \"C\" LIMIT 128",
        ))
        .bind(projects)
        .bind(status)
        .bind(position.0)
        .bind(&position.1)
        .bind(&position.2)
        .fetch_all(&mut *db)
        .await?;
        if rows.is_empty() {
            break;
        }
        for entry in rows {
            let ready = draft_ready(db, &entry).await?;
            position = (entry.kind, entry.project, entry.id);
            if !ready {
                continue;
            }
            append_ready(
                (entry.row.0, entry.revisions.0),
                &position,
                request,
                page,
                digest,
                &mut selected,
            )?;
        }
    }
    page.rows
        .0
        .sort_unstable_by(|a, b| (a.0, &a.1, &a.2).cmp(&(b.0, &b.1, &b.2)));
    Ok(())
}

async fn draft_ready(db: &mut PgConnection, entry: &Row) -> Result<bool, Error> {
    let project = &entry.project;
    let round = media::get_record(
        db,
        project,
        media::ROUND,
        entry.row.0["round_id"].as_str().ok_or(Error::Conflict)?,
    )
    .await
    .map_err(media_error)?;
    let (definition, context) = media::rounds::parts(db, &round)
        .await
        .map_err(media_error)?;
    if definition.body["schema"]["layout"]["review_in_draft"] != true {
        return Ok(false);
    }
    let item = media::get_record(db, project, media::ITEM, &entry.id)
        .await
        .map_err(media_error)?;
    let target = media::rounds::draft_target(db, &item)
        .await
        .map_err(media_error)?;
    Ok(
        media::rounds::preview(db, &item, &target, &definition, &context)
            .await
            .map_err(media_error)?["publication_ready"]
            == true,
    )
}

fn media_error(fault: media::Fault) -> Error {
    match fault {
        media::Fault::Auth(error) => error.into(),
        media::Fault::Rule(_, _) => Error::Conflict,
    }
}

/// Select the canonical review context shape after owner project admission.
pub struct OwnerReviewRead<'a> {
    pub project: &'a str,
    pub request: &'a str,
    pub principal: &'a str,
    pub args: &'a Value,
    pub method: &'static str,
    pub archives: &'a Archives,
}

pub async fn review_projection(
    proof: &DirectionProof<'_>,
    db: &mut PgConnection,
    read: OwnerReviewRead<'_>,
) -> Result<Value, ReadError> {
    if read.method == "review_context"
        && read.args.as_object().is_some_and(|args| {
            args.keys()
                .all(|key| matches!(key.as_str(), "review_request_id" | "project_id"))
        })
    {
        return review_context(proof, db, read.project, read.request, read.principal).await;
    }
    let result = owner_context_with_archives(
        db,
        read.project,
        read.request,
        read.args,
        read.principal,
        read.archives,
    )
    .await?;
    if read.method == "review_prepare" {
        return prepare_review_reply(result, read.args);
    }
    Ok(result)
}

async fn review_context(
    proof: &DirectionProof<'_>,
    db: &mut PgConnection,
    project: &str,
    review: &str,
    principal: &str,
) -> Result<Value, ReadError> {
    let mut projection = checklist_store_owner::request_detail::review_target(db, project, review)
        .await?
        .ok_or(Error::NotFound)?;
    let task = projection["task"]["id"].as_str().ok_or(Error::Conflict)?;
    let manifest = projection["target_manifest"]["id"]
        .as_str()
        .ok_or(Error::Conflict)?;
    let previous =
        checklist_store_owner::retained_inspection::prior_review(db, project, task, manifest)
            .await?;
    projection["direction_cursor"] =
        json!(owner_direction_cursor(proof, db, project, task, principal).await?);
    projection["previous_inspection_targets"] = json!(previous);
    Ok(projection)
}

pub struct WorkspaceSnapshot {
    pub db: Transaction<'static, Postgres>,
    pub projects: Vec<String>,
    pub binding: Value,
    subject: ActivitySubject,
    identity: Identity,
    writable: bool,
}

impl WorkspaceSnapshot {
    pub async fn read(
        primary: &Primary,
        authority: &impl AuthorizeActivity,
    ) -> Result<Self, AuthError> {
        let (mut db, installation) = primary.begin(Lane::Snapshot).await?;
        let coverage = authority
            .authorize(
                &mut db,
                ActivityRequest {
                    method: "workspace",
                    project: None,
                },
            )
            .await?;
        if coverage.subject().audience != Audience::Owner {
            return Err(Error::Unauthorized.into());
        }
        Ok(Self {
            db,
            projects: coverage
                .project_ids()
                .into_iter()
                .map(str::to_owned)
                .collect(),
            binding: coverage.binding(primary.identity()),
            subject: coverage.subject().clone(),
            identity: primary.identity(),
            writable: installation.writable,
        })
    }
}
async fn scoped_projects(
    db: &mut PgConnection,
    allowed: &[String],
    project: Option<&str>,
    allow_archived: bool,
) -> Result<Vec<String>, Error> {
    if project.is_some_and(|id| !allowed.iter().any(|allowed| allowed == id)) {
        return Err(Error::Unauthorized);
    }
    Ok(sqlx::query_scalar(
        "SELECT id::text FROM checklist.projects WHERE id::text=ANY($1::text[])
         AND ($2::text IS NULL OR id=$2) AND (NOT archived OR ($2 IS NOT NULL AND $3)) ORDER BY id",
    )
    .bind(allowed)
    .bind(project)
    .bind(allow_archived)
    .fetch_all(db)
    .await?)
}
pub fn validate_query(input: &WorkspaceQuery) -> Result<(), Error> {
    input.status().map(|_| ())
}

#[derive(Clone, Copy)]
struct PageRequest<'a> {
    projects: &'a [&'a str],
    status: &'a str,
    after: &'a cursor::SortKey,
    limit: usize,
}
async fn read_page(
    db: &mut PgConnection,
    request: PageRequest<'_>,
) -> Result<(WorkspacePage, String), Error> {
    let PageRequest {
        projects,
        status,
        after,
        limit,
    } = request;
    let wanted = if status == "legacy" { "open" } else { status };
    let mut page = sqlx::query_as::<_, WorkspacePage>(concat!(
        include_str!("workspace.sql"),
        include_str!("workspace_page.sql"),
    ))
    .bind(projects)
    .bind(status)
    .bind(after.0)
    .bind(&after.1)
    .bind(&after.2)
    .bind(wanted)
    .bind((limit + 1) as i64)
    .fetch_one(&mut *db)
    .await
    .map_err(Error::from)?;
    if !page.manifests_valid {
        return Err(Error::Conflict);
    }
    let mut digest = Context::new(&SHA256);
    digest.update(&page.digest);
    if status != "legacy" {
        append_retained_drafts(db, request, &mut page, &mut digest).await?;
    }
    let snapshot = Digest::from_slice(digest.finish().as_ref())
        .map_err(Error::from)?
        .to_string();
    Ok((page, snapshot))
}
fn project_rows(rows: Vec<PageRow>, limit: usize) -> (Vec<Value>, bool, Option<cursor::SortKey>) {
    let mut output = Vec::with_capacity(limit);
    let mut bytes_left = 192 * 1024;
    let mut has_more = false;
    let mut last = None;
    for (kind, project, id, row) in rows {
        let bytes = row.to_string().len() + 1;
        if bytes > bytes_left || output.len() == limit {
            has_more = true;
            break;
        }
        bytes_left -= bytes;
        output.push(row);
        last = Some((kind, project, id));
    }
    (output, has_more, last)
}

fn append_ready(
    row: (Value, Value),
    position: &cursor::SortKey,
    request: PageRequest<'_>,
    page: &mut WorkspacePage,
    digest: &mut Context,
    selected: &mut usize,
) -> Result<(), Error> {
    digest.update(Digest::canonical(&(&row.0, &row.1))?.as_bytes());
    page.actionable += 1;
    if request.status == "open" {
        page.total += 1;
        if position > request.after && *selected <= request.limit {
            let (kind, project, id) = position.clone();
            page.rows.0.push((kind, project, id, row.0));
            *selected += 1;
        }
    }
    Ok(())
}
