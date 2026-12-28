use super::{project_list, taxonomy};
use crate::browser_protocol::View;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadState};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashSet};

type Unit = (String, Option<String>, Option<String>, i64);

#[derive(sqlx::FromRow)]
struct Window {
    scoped: i64,
    matched: i64,
    window: Value,
    search_fits: bool,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Input {
    view: Option<View>,
    text: String,
    limit: Option<i64>,
    locale: Option<String>,
    archived: bool,
    cursor: Option<String>,
    status_ids: Vec<String>,
    keys: Option<Vec<String>>,
    ids: Option<Vec<String>>,
    facets: Option<String>,
    fields: Vec<String>,
    detail_level: Option<Value>,
    epic_id: Option<String>,
    triage_id: Option<String>,
    http_summary: Option<String>,
}

mod browser;
pub use browser::{
    BrowserUnits, browser_ticket_counts, browser_ticket_units, owner_visible_message,
};

mod capture;
mod counts;
mod etag;
mod fast;
mod keyset;
mod projection;
mod query;
mod scope;
mod summary;

pub use keyset::{KeyedUnit, TicketCursor};

struct QueryContext<'a> {
    input: &'a Input,
    ids: &'a [&'a str],
    fields: &'a BTreeSet<String>,
    query_input: Value,
}
struct SearchPage {
    scoped: i64,
    matched: i64,
    units: Vec<Unit>,
    more: bool,
    next: Option<String>,
    previous: Option<String>,
    binding: String,
    query_key: String,
    now: i64,
    pattern: String,
}
struct Projected {
    tasks: Vec<Value>,
    ordinary: Vec<String>,
    groups: Vec<Value>,
}
impl Input {
    fn owner_view(&self) -> bool {
        self.view.is_some()
    }
    fn query(&self) -> &str {
        if self.owner_view() {
            self.text.trim()
        } else {
            &self.text
        }
    }
    fn locale(&self) -> &str {
        self.locale.as_deref().unwrap_or("en-US")
    }
    fn limit(&self) -> i64 {
        self.limit.unwrap_or(200).clamp(1, 200)
    }
    fn surface(&self) -> &str {
        self.view
            .as_ref()
            .map_or("tickets", |view| view.surface.as_str())
    }
    fn skip_facets(&self) -> bool {
        self.cursor.is_some() || self.ids.is_some() || self.facets.as_deref() == Some("none")
    }
}
#[derive(Serialize, sqlx::FromRow)]
pub struct ProjectRevision {
    id: String,
    revision: i64,
    archived: bool,
    icon_ok: bool,
    next_number: i64,
    next_epic_number: i64,
    next_triage_number: i64,
    workspace_label: Option<String>,
}

pub async fn project_revisions(
    db: &mut PgConnection,
    ids: &[&str],
    include_archived: bool,
    include_full: bool,
    include_workspace: bool,
) -> Result<Vec<ProjectRevision>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    Ok(sqlx::query_as(include_str!("ticket_page/project_revisions.sql"))
        .bind(ids)
        .bind(include_archived)
        .bind(include_full)
        .bind(include_workspace)
        .fetch_all(db)
        .await?)
}

pub fn revisions_from_projects(projects: &[Value], include_full: bool) -> Vec<ProjectRevision> {
    let mut rows: Vec<_> = projects
        .iter()
        .filter_map(|row| {
            let icon_ok = include_full
                && row.pointer("/icon_asset/availability")
                    == Some(&Value::String("available".into()));
            let counter = |field| include_full.then(|| row[field].as_i64()).flatten().unwrap_or(0);
            Some(ProjectRevision {
                id: row["id"].as_str()?.to_owned(),
                revision: row["revision"].as_i64()?,
                archived: row["archived"].as_bool().unwrap_or(false),
                icon_ok,
                next_number: counter("next_number"),
                next_epic_number: counter("next_epic_number"),
                next_triage_number: counter("next_triage_number"),
                workspace_label: include_full
                    .then(|| row["workspace_label"].as_str().map(str::to_owned))
                    .flatten(),
            })
        })
        .collect();
    rows.sort_by(|a, b| a.id.cmp(&b.id));
    rows
}

async fn load_owner_revisions(
    db: &mut PgConnection,
    input: &Input,
    state: &ReadState<'_>,
) -> Result<(Option<Vec<Value>>, Vec<ProjectRevision>), Fault> {
    if !input.owner_view() {
        return Ok((None, Vec::new()));
    }
    let has_validator = input.http_summary.as_deref().is_some_and(|s| !s.is_empty());
    if has_validator && input.surface() != "overview" {
        let ids: Vec<&str> = state.grants.iter().map(|(id, _)| id.as_str()).collect();
        return Ok((None, project_revisions(db, &ids, true, true, state.owner).await?));
    }
    let projects = project_list(db, state).await?;
    let revisions = revisions_from_projects(&projects, true);
    Ok((Some(projects), revisions))
}

fn matched_precomputed<'a>(input: &Input, tags: Option<&'a etag::PrecomputedTags>) -> Option<&'a str> {
    if input.surface() == "overview" {
        return None;
    }
    etag::match_previous(input, tags?)
}

struct HydrateInput {
    preloaded_projects: Option<Vec<Value>>,
    compact: bool,
    tags: Option<etag::PrecomputedTags>,
}

async fn hydrate_page(
    db: &mut PgConnection,
    context: &QueryContext<'_>,
    state: &ReadState<'_>,
    page: &SearchPage,
    mut extra: HydrateInput,
) -> Result<Value, Fault> {
    let projected = projection::hydrate(db, &page.units, context, state.owner).await?;
    let mut data = if context.input.owner_view() {
        let projects = match extra.preloaded_projects.take() {
            Some(projects) => projects,
            None => project_list(db, state).await?,
        };
        projection::owner(db, context, state, page, projected, &projects).await?
    } else {
        json!({"tasks":projected.tasks,"total":page.matched,"has_more":page.more,"next_cursor":page.next,"previous_cursor":page.previous})
    };
    scope::compact_reply(&mut data, extra.compact);
    let cursor_bearing = context.input.owner_view() || page.more || page.previous.is_some();
    etag::attach_tag(&mut data, extra.tags, cursor_bearing);
    Ok(data)
}

fn page_input(args: &Value, state: &ReadState<'_>) -> Result<Input, Fault> {
    let input: Input = serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
    scope::validate(&input, state)?;
    Ok(input)
}

/// A source filter can leave no rows to hydrate. Still validate the requested
/// projection and report the same detail level as a populated page.
pub async fn empty_page_is_compact(
    db: &mut PgConnection,
    ids: &[&str],
    args: &Value,
    state: &ReadState<'_>,
) -> Result<bool, Fault> {
    let input = page_input(args, state)?;
    let (_, compact) = scope::selected_fields(db, ids, &input).await?;
    Ok(compact)
}

pub async fn page(
    db: &mut PgConnection,
    project: Option<&str>,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<(Value, String), Fault> {
    let mut input = page_input(args, state)?;
    let (preloaded_projects, revisions) = load_owner_revisions(db, &input, state).await?;
    let ids = scope::ids(project, input.owner_view(), &revisions, state)?;
    scope::resolve_groups(db, &mut input, &ids).await?;
    let (fields, compact) = scope::selected_fields(db, &ids, &input).await?;
    let query_input = query::input(db, &input).await?;
    let context = QueryContext { input: &input, ids: &ids, fields: &fields, query_input };
    let captured = capture::capture(db, state, &context, &revisions).await?;
    let tags = etag::precompute(&input, state, project, &captured.validator_base, captured.now)?;
    if let Some(matched) = matched_precomputed(&input, tags.as_ref()) {
        return Ok((json!({"_http_ticket_etag": matched}), captured.validator_base));
    }
    let page = query::read_after_capture(db, state, &context, captured).await?;
    let validator = query::validator(&input, &page);
    let extra = HydrateInput { preloaded_projects, compact, tags };
    let data = hydrate_page(db, &context, state, &page, extra).await?;
    Ok((data, validator))
}
