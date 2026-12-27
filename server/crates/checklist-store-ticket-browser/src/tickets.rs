use crate::{
    PageRows, PageWindow, ReaderRights,
    facets::{cap_status_counts, inline_taxonomy, typed_row},
    groups,
};
use checklist_domain::protocol::{
    ReadQuery,
    dto::{Facet, TicketUnit},
};
use checklist_store_core::Error;
use checklist_store_project_service::projects::ticket_page::{
    BrowserUnits, KeyedUnit, TicketCursor, browser_ticket_counts, browser_ticket_units,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

mod detail;
mod requirements;
mod sections;
pub mod sources;
mod step;
mod summary;

pub use detail::detail;
pub use sections::{SectionRequest, section};
pub use summary::summary_many;
pub(crate) use summary::triage_members;

const MAX_INLINE_FACETS: usize = 500;

const BOUNDED_EPICS_SQL: &str =
    "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name)
     FROM checklist.epics WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT $2";

const BOUNDED_TRIAGES_SQL: &str =
    "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name)
     FROM checklist.triages WHERE project_id=ANY($1::text[]) ORDER BY storage_order LIMIT $2";

pub async fn page(
    db: &mut PgConnection,
    ids: &[&str],
    query: &ReadQuery,
    window: &PageWindow,
    rights: ReaderRights<'_>,
) -> Result<PageRows, Error> {
    if let Some(ticket_ids) = query.ticket_ids() {
        return delta_page(db, ids, query, &ticket_ids, rights).await;
    }
    let cursor = window
        .cursor_bytes
        .as_deref()
        .map(TicketCursor::from_bytes)
        .transpose()?;
    let BrowserUnits {
        scoped,
        matched,
        units,
        categories,
        matched_counts,
    } = if sources::has_source_filter(query) {
        sources::source_browser_units(db, ids, query, cursor.as_ref()).await?
    } else {
        browser_ticket_units(db, ids, query, cursor.as_ref()).await?
    };
    let filtered = has_filter_or_search(query);
    let (rows, keys) = hydrate_units(db, units, rights, filtered, matched_counts).await?;
    let skip_facets = window.cursor_bytes.is_some() || query.skip_facets();
    let facets_value = if skip_facets {
        empty_facets()
    } else {
        inline_facets(db, ids).await?
    };
    let metadata = json!({
        "counts": {
            "scoped": scoped.to_string(),
            "matched": matched.to_string(),
            "categories": categories,
        },
        "facets": facets_value,
    });
    Ok(PageRows {
        rows,
        metadata,
        keys: Some(keys),
    })
}

pub(crate) fn has_filter_or_search(query: &ReadQuery) -> bool {
    if query.get("text").is_some_and(|t| !t.trim().is_empty()) {
        return true;
    }
    let Some(filter) = query.ticket_filter() else {
        return false;
    };
    let v = &filter.view;
    v.status_filter != "all"
        || v.tag_filter != "all"
        || !v.tag_ids.as_deref().unwrap_or(&[]).is_empty()
        || !is_all(v.planned_assignee.as_deref())
        || !is_all(v.actual_assignee.as_deref())
        || !is_all(v.epic_id.as_deref())
        || !is_all(v.triage_id.as_deref())
        || !is_all(v.source_provider.as_deref())
        || !is_all(v.external_state.as_deref())
}

fn is_all(value: Option<&str>) -> bool {
    matches!(value, None | Some("all"))
}

async fn hydrate_units(
    db: &mut PgConnection,
    units: Vec<KeyedUnit>,
    rights: ReaderRights<'_>,
    filtered: bool,
    mut matched_counts: HashMap<(String, String), Value>,
) -> Result<(Vec<Value>, Vec<Vec<u8>>), Error> {
    let ticket_keys: Vec<(&str, &str)> = units
        .iter()
        .filter_map(|u| u.id.as_deref().map(|id| (u.project_id.as_str(), id)))
        .collect();
    let triage_keys: Vec<(&str, &str)> = units
        .iter()
        .filter_map(|u| {
            u.id.is_none()
                .then(|| u.group_id.as_deref().map(|id| (u.project_id.as_str(), id)))
                .flatten()
        })
        .collect();
    let mut tickets = summary::summary_many(db, &ticket_keys, rights).await?;
    let mut triages = groups::triage_many(db, &triage_keys).await?;
    let mut rows = Vec::with_capacity(units.len());
    let mut keys = Vec::with_capacity(units.len());
    for unit in units {
        keys.push(unit.cursor.to_bytes()?);
        let entry = build_unit_row(unit, &mut tickets, &mut triages, filtered, &mut matched_counts)?;
        rows.push(typed_row::<TicketUnit>(entry)?);
    }
    Ok((rows, keys))
}

fn build_unit_row(
    unit: KeyedUnit,
    tickets: &mut HashMap<(String, String), Value>,
    triages: &mut HashMap<(String, String), Value>,
    filtered: bool,
    matched_counts: &mut HashMap<(String, String), Value>,
) -> Result<Value, Error> {
    if let Some(task) = unit.id {
        let summary = tickets
            .remove(&(unit.project_id, task))
            .ok_or(Error::NotFound)?;
        return Ok(json!({"kind": "ticket", "ticket": summary}));
    }
    let triage_id = unit.group_id.ok_or(Error::Conflict)?;
    let key = (unit.project_id, triage_id);
    let mut triage = triages.remove(&key).ok_or(Error::NotFound)?;
    if filtered {
        let raw = matched_counts.remove(&key).unwrap_or_else(|| json!([]));
        triage["matched_counts"] = json!(cap_status_counts(raw)?);
    }
    Ok(json!({"kind": "triage", "triage": triage}))
}

async fn delta_page(
    db: &mut PgConnection,
    project_ids: &[&str],
    query: &ReadQuery,
    ids: &[&str],
    rights: ReaderRights<'_>,
) -> Result<PageRows, Error> {
    let trash_surface = query
        .ticket_filter()
        .is_some_and(|f| f.view.surface == "trash");
    let summaries = summary::summary_by_ids(db, project_ids, ids, rights, trash_surface).await?;
    let mut rows = Vec::with_capacity(summaries.len());
    for summary in summaries {
        rows.push(typed_row::<TicketUnit>(
            json!({"kind": "ticket", "ticket": summary}),
        )?);
    }
    let (scoped, categories) = browser_ticket_counts(db, project_ids, query).await?;
    let matched = rows.len() as i64;
    let metadata = json!({
        "counts": {
            "scoped": scoped.max(matched).to_string(),
            "matched": matched.to_string(),
            "categories": categories,
        },
        "facets": empty_facets(),
    });
    Ok(PageRows {
        rows,
        metadata,
        keys: None,
    })
}

fn empty_facets() -> Value {
    json!({"statuses": [], "tags": [], "epics": [], "triages": []})
}

async fn inline_facets(db: &mut PgConnection, ids: &[&str]) -> Result<Value, Error> {
    let (statuses, tags) = inline_taxonomy(db, ids, MAX_INLINE_FACETS).await?;
    let epics = bounded_facets(db, ids, BOUNDED_EPICS_SQL).await?;
    let triages = bounded_facets(db, ids, BOUNDED_TRIAGES_SQL).await?;
    let sources = sources::load_sources_facet(db, ids).await?;
    Ok(json!({
        "statuses": statuses,
        "tags": tags,
        "epics": epics,
        "triages": triages,
        "sources": sources,
    }))
}

async fn bounded_facets(
    db: &mut PgConnection,
    ids: &[&str],
    query: &'static str,
) -> Result<Vec<Value>, Error> {
    let rows: Vec<Value> = sqlx::query_scalar(query)
        .bind(ids)
        .bind(MAX_INLINE_FACETS as i64)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(typed_row::<Facet>).collect()
}
