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
pub async fn page(
    db: &mut PgConnection,
    project: Option<&str>,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<(Value, String), Fault> {
    let mut input: Input = serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
    scope::validate(&input, state)?;
    let projects = if input.owner_view() {
        project_list(db, state).await?
    } else {
        Vec::new()
    };
    let ids = scope::ids(project, input.owner_view(), &projects, state)?;
    scope::resolve_groups(db, &mut input, &ids).await?;
    let (fields, compact) = scope::selected_fields(db, &ids, &input).await?;
    let query_input = query::input(db, &input).await?;
    let context = QueryContext {
        input: &input,
        ids: &ids,
        fields: &fields,
        query_input,
    };
    let page = query::read(db, state, &context).await?;
    let validator = query::validator(&input, &page);
    let projected = projection::hydrate(db, &page.units, &context, state.owner).await?;
    let mut data = if input.owner_view() {
        projection::owner(db, &context, state, &page, projected, &projects).await?
    } else {
        json!({"tasks":projected.tasks,"total":page.matched,"has_more":page.more,"next_cursor":page.next,"previous_cursor":page.previous})
    };
    scope::compact_reply(&mut data, compact);
    etag::tag_response(&mut data, &input, state, project, &validator)?;
    Ok((data, validator))
}
