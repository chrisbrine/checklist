//! Owner projections over the retained session and communication records.

mod page;
mod received;
pub mod t3;

pub use received::{ReceivedQuery, received, received_body};

use crate::{
    Error,
    activity::Coverage,
    base::Lane,
    identity::{AuthError, IdentityService},
    projects::ResourceView,
};
use checklist_domain::identity::{Audience, identifier_valid};
use page::{Boundary, Page, PageRow};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use std::sync::Arc;

const MAX_PROJECTS: i64 = 2048;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RosterQuery {
    pub project_id: Option<String>,
    pub machine_id: Option<String>,
    pub include_ended: Option<bool>,
    pub limit: Option<u8>,
    pub cursor: Option<String>,
}

pub async fn roster(
    identity: Arc<IdentityService>,
    access: &str,
    query: &RosterQuery,
    cursor_key: &[u8; 32],
) -> Result<ResourceView, AuthError> {
    let project = query.project_id.as_deref();
    let machine = query.machine_id.as_deref();
    validate_selector(project)?;
    validate_selector(machine)?;
    if machine.is_none() && query.include_ended.is_some() {
        return Err(Error::InvalidInput.into());
    }
    let limit = page::limit(query.limit)?;
    let include_ended = query.include_ended.unwrap_or(false);
    let incarnation = identity.store.identity();
    let (mut tx, coverage) = owner_snapshot(identity, access, project).await?;
    let projects = coverage.project_ids();
    let scope = json!([
        coverage.binding(incarnation),
        "agents_roster",
        project,
        machine,
        include_ended,
        limit
    ]);
    let page = Page::new(cursor_key, &scope, limit, query.cursor.as_deref())?;
    let after = page.after().map_or("", |point| point.id.as_str());
    let family = match machine {
        None => "computers",
        Some(_) if include_ended => "sessions",
        Some(_) => "current",
    };
    let mut revision_projects = projects.clone();
    if project.is_none() && machine.is_none() {
        revision_projects.push("");
    }
    let digest = scope_revision(&mut tx, &revision_projects, family, machine.unwrap_or("")).await?;
    let selected: Vec<(String, Value)> = sqlx::query_as(include_str!("roster.sql"))
        .bind(&projects)
        .bind(project)
        .bind(machine)
        .bind(include_ended)
        .bind(after)
        .bind(i64::from(limit) + 1)
        .fetch_all(&mut *tx)
        .await?;
    let rows = selected.into_iter().map(|(id, item)| PageRow {
        boundary: Boundary {
            id,
            ..Boundary::default()
        },
        item,
    });
    let view = page.finish(&digest, rows, None)?;
    tx.commit().await?;
    Ok(view)
}

async fn owner_snapshot(
    identity: Arc<IdentityService>,
    access: &str,
    project: Option<&str>,
) -> Result<(Transaction<'static, Postgres>, Coverage), AuthError> {
    if access.starts_with("agent.access.") || access.starts_with("machine.access.") {
        return Err(Error::Unauthorized.into());
    }
    let (mut tx, state) = identity.store.begin(Lane::Snapshot).await?;
    let subject = identity
        .check_access(&mut tx, access, Audience::Owner, state.authority_epoch)
        .await?;
    let projects: Vec<(String, i64)> = sqlx::query_as(
        "SELECT project_id::text,generation::bigint FROM checklist.project_grants
         WHERE issuer_id=$1 AND revoked_at IS NULL AND ($2::text IS NULL OR project_id=$2 COLLATE \"C\")
         ORDER BY project_id LIMIT $3",
    )
    .bind(subject.issuer_id())
    .bind(project)
    .bind(MAX_PROJECTS + 1)
    .fetch_all(&mut *tx)
    .await?;
    if project.is_some() && projects.is_empty() {
        return Err(Error::Unauthorized.into());
    }
    let coverage = Coverage::new(subject, projects, None)?;
    Ok((tx, coverage))
}

fn validate_selector(value: Option<&str>) -> Result<(), Error> {
    if value.is_some_and(|id| !identifier_valid(id)) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

async fn session_visible(
    db: &mut PgConnection,
    projects: &[&str],
    session: &str,
) -> Result<(), Error> {
    let visible: bool = sqlx::query_scalar(
        "SELECT EXISTS (
           SELECT FROM unnest($1::text[]) p(id)
           JOIN checklist.agents_roster_sessions s ON s.project_id=p.id COLLATE \"C\" AND s.session_id=$2
        )",
    )
    .bind(projects)
    .bind(session)
    .fetch_one(db)
    .await?;
    if visible {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

async fn scope_revision(
    db: &mut PgConnection,
    projects: &[&str],
    family: &str,
    selector: &str,
) -> Result<Vec<u8>, Error> {
    Ok(sqlx::query_scalar(include_str!("scope_revision.sql"))
        .bind(projects)
        .bind(family)
        .bind(selector)
        .fetch_one(db)
        .await?)
}
