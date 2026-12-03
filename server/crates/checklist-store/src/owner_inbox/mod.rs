//! Owner-only Needs You projections. The production registry owns composition.

mod cursor;
mod detail;

pub use cursor::WorkspaceCursorKey;
pub use detail::{
    request_detail, request_detail_from_row, review_context, validate_form, validate_form_from_row,
    validate_review_answer,
};

use crate::{
    Error, Store,
    activity::{ActivityRequest, AuthorizeActivity},
    base::Lane,
    identity::{ActivityAuthority, AuthError, IdentityService},
    media_authoring as media,
};
use checklist_domain::identity::{Digest, identifier_valid};
use ring::digest::{Context, SHA256};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, types::Json};
use std::sync::Arc;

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
    store: &Store,
    identity: Arc<IdentityService>,
    access: &str,
    input: &WorkspaceQuery,
    cursors: &WorkspaceCursorKey,
) -> Result<Value, AuthError> {
    if access.starts_with("agent.access.") || access.starts_with("machine.access.") {
        return Err(Error::Unauthorized.into());
    }
    let status = input.status()?;
    let authority = ActivityAuthority::new(identity, access)?;
    let (mut db, _) = store.begin(Lane::Snapshot).await?;
    let coverage = authority
        .authorize(
            &mut db,
            ActivityRequest {
                method: "workspace",
                project: None,
            },
        )
        .await?;
    let projects = coverage.project_ids();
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
    let scope = cursors.scope(&coverage.binding(store.identity()), status, limit)?;
    let boundary = input
        .cursor
        .as_ref()
        .map(|token| cursors.open(&scope, token))
        .transpose()?;
    let wanted = if status == "legacy" { "open" } else { status };
    let first = (-1, String::new(), String::new());
    let after = boundary.as_ref().map_or(&first, |page| &page.after);
    let mut page = sqlx::query_as::<_, WorkspacePage>(concat!(
        include_str!("workspace.sql"),
        include_str!("workspace_page.sql"),
    ))
    .bind(&projects)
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
        return Err(Error::Conflict.into());
    }
    let mut digest = Context::new(&SHA256);
    digest.update(&page.digest);
    if status != "legacy" {
        append_retained_drafts(
            &mut db,
            &projects,
            status,
            after,
            limit,
            &mut page,
            &mut digest,
        )
        .await?;
    }
    let snapshot = Digest::from_slice(digest.finish().as_ref())
        .map_err(Error::from)?
        .to_string();
    let mut output = Vec::with_capacity(limit);
    let mut bytes_left = 192 * 1024;
    let mut has_more = false;
    let mut last = None;
    for (kind, project, id, row) in page.rows.0 {
        let bytes = row.to_string().len() + 1;
        if bytes > bytes_left || output.len() == limit {
            has_more = true;
            break;
        }
        bytes_left -= bytes;
        output.push(row);
        last = Some((kind, project, id));
    }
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
    projects: &[&str],
    status: &str,
    after: &cursor::SortKey,
    limit: usize,
    page: &mut WorkspacePage,
    digest: &mut Context,
) -> Result<(), Error> {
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
            digest.update(Digest::canonical(&(&entry.row.0, &entry.revisions.0))?.as_bytes());
            page.actionable += 1;
            if status == "open" {
                page.total += 1;
                if &position > after && selected <= limit {
                    let (kind, project, id) = position.clone();
                    page.rows.0.push((kind, project, id, entry.row.0));
                    selected += 1;
                }
            }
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
