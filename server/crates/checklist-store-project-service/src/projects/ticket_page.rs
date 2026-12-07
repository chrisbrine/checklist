use super::{project_list, taxonomy};
use checklist_domain::identity::{Digest, identifier_valid};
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

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct View {
    surface: String,
    status_filter: String,
    tag_filter: String,
    group_by: String,
    order_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tag_mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    planned_assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    actual_assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    epic_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    triage_id: Option<String>,
}

impl View {
    fn validate(&self) -> Result<(), Error> {
        if !matches!(
            self.surface.as_str(),
            "tickets" | "overview" | "archived" | "trash"
        ) || !matches!(self.group_by.as_str(), "status" | "epic" | "none")
            || !matches!(
                self.order_by.as_str(),
                "manual" | "priority" | "updated_desc"
            )
            || self.status_filter.len() > 4000
            || self.tag_filter.len() > 4000
            || self
                .tag_mode
                .as_deref()
                .is_some_and(|m| !matches!(m, "any" | "all" | "none"))
            || [
                &self.planned_assignee,
                &self.actual_assignee,
                &self.epic_id,
                &self.triage_id,
            ]
            .into_iter()
            .flatten()
            .any(|value| value.is_empty() || value.len() > 4000 || value.contains('\0'))
            || self.tag_ids.as_ref().is_some_and(|ids| {
                ids.len() > 100
                    || ids.iter().collect::<HashSet<_>>().len() != ids.len()
                    || ids
                        .iter()
                        .any(|id| id.is_empty() || id.len() > 4000 || id.contains('\0'))
            })
        {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }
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
    epic_id: Option<String>,
    triage_id: Option<String>,
    http_summary: Option<String>,
}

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
pub async fn page(
    db: &mut PgConnection,
    project: Option<&str>,
    args: &Value,
    state: &ReadState<'_>,
) -> Result<(Value, String), Fault> {
    let input: Input = serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
    scope::validate(&input, state)?;
    let projects = if input.owner_view() {
        project_list(db, state).await?
    } else {
        Vec::new()
    };
    let ids = scope::ids(project, input.owner_view(), &projects, state)?;
    scope::check_groups(db, &input, &ids).await?;
    let fields = scope::selected_fields(db, &ids, &input.fields).await?;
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
    etag::tag_response(&mut data, &input, state, project, &validator)?;
    Ok((data, validator))
}
