use super::{project_list, taxonomy};
use crate::browser_protocol::View;
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use checklist_store_projects::{Fault, ReadState};
use serde::Deserialize;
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
    fields: Vec<String>,
    detail_level: Option<Value>,
    epic_id: Option<String>,
    triage_id: Option<String>,
    http_summary: Option<String>,
}

mod browser;
pub use browser::{BrowserUnits, browser_ticket_units, owner_visible_message};

mod etag;
mod projection;
mod query;
mod scope;
mod summary;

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
}
pub async fn project_revisions(
    db: &mut PgConnection,
    ids: &[&str],
    include_archived: bool,
    include_icon_ok: bool,
) -> Result<Vec<(String, i64, bool, bool)>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = if include_icon_ok {
        "SELECT p.id::text,p.revision::bigint,p.archived,
                CASE WHEN jsonb_typeof(p.details->'icon_asset')='object' THEN
                  (SELECT count(*)=1 FROM (
                     SELECT 1 FROM checklist.object_references r
                     JOIN checklist.objects o ON o.id=r.object_id
                     WHERE r.project_id=p.id AND r.ref_id=p.id AND r.ref_kind='project'
                       AND r.representation='icon' AND r.ticket_id IS NULL AND r.active
                       AND o.project_id=p.id AND o.ticket_id IS NULL AND o.kind='project_icon'
                       AND o.state='available' AND o.bucket_role='managed'
                       AND o.provider_version IS NULL AND o.size>0
                     LIMIT 2
                   ) candidate)
                ELSE false END
         FROM checklist.projects p
         WHERE p.id=ANY($1::text[]) AND ($2 OR NOT p.archived) ORDER BY p.id"
    } else {
        "SELECT id::text,revision::bigint,archived,false
         FROM checklist.projects
         WHERE id=ANY($1::text[]) AND ($2 OR NOT archived) ORDER BY id"
    };
    Ok(sqlx::query_as(sql)
        .bind(ids)
        .bind(include_archived)
        .fetch_all(db)
        .await?)
}

pub fn revisions_from_projects(
    projects: &[Value],
    include_icon_ok: bool,
) -> Vec<(String, i64, bool, bool)> {
    let mut rows: Vec<_> = projects
        .iter()
        .filter_map(|row| {
            let icon_ok = include_icon_ok
                && row.pointer("/icon_asset/availability")
                    == Some(&Value::String("available".into()));
            Some((
                row["id"].as_str()?.to_owned(),
                row["revision"].as_i64()?,
                row["archived"].as_bool().unwrap_or(false),
                icon_ok,
            ))
        })
        .collect();
    rows.sort_by(|a, b| a.0.cmp(&b.0));
    rows
}

async fn load_owner_revisions(
    db: &mut PgConnection,
    input: &Input,
    state: &ReadState<'_>,
) -> Result<(Option<Vec<Value>>, Vec<(String, i64, bool, bool)>), Fault> {
    if !input.owner_view() {
        return Ok((None, Vec::new()));
    }
    let has_validator = input.http_summary.as_deref().is_some_and(|s| !s.is_empty());
    if has_validator && input.surface() != "overview" {
        let ids: Vec<&str> = state.grants.iter().map(|(id, _)| id.as_str()).collect();
        return Ok((None, project_revisions(db, &ids, true, true).await?));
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

pub async fn page(
    db: &mut PgConnection,
    project: Option<&str>,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<(Value, String), Fault> {
    let mut input: Input = serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
    scope::validate(&input, state)?;
    let (preloaded_projects, revisions) = load_owner_revisions(db, &input, state).await?;
    let ids = scope::ids(project, input.owner_view(), &revisions, state)?;
    scope::resolve_groups(db, &mut input, &ids).await?;
    let (fields, compact) = scope::selected_fields(db, &ids, &input).await?;
    let query_input = query::input(db, &input).await?;
    let context = QueryContext { input: &input, ids: &ids, fields: &fields, query_input };
    let captured = query::capture(db, state, &context, &revisions).await?;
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
