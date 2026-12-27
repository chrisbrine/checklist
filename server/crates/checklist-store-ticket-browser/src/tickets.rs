use crate::{
    PageRows, PageWindow,
    facets::{detail_envelope, inline_taxonomy, keyed_batch, typed_row},
    groups,
};
use checklist_domain::protocol::{
    MAX_ROWS, ReadQuery,
    dto::{Facet, TicketDetail, TicketSummary, TicketUnit},
};
use checklist_store_core::Error;
use checklist_store_project_service::projects::ticket_page::{
    BrowserUnits, KeyedUnit, TicketCursor, browser_ticket_counts, browser_ticket_units,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

mod sections;
pub mod sources;

pub use sections::section;

const MAX_INLINE_FACETS: usize = 500;

pub async fn page(
    db: &mut PgConnection,
    ids: &[&str],
    query: &ReadQuery,
    window: &PageWindow,
) -> Result<PageRows, Error> {
    if let Some(ticket_ids) = query.ticket_ids() {
        return delta_page(db, ids, query, &ticket_ids).await;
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
    } = if sources::has_source_filter(query) {
        sources::source_browser_units(db, ids, query, cursor.as_ref()).await?
    } else {
        browser_ticket_units(db, ids, query, cursor.as_ref()).await?
    };
    let (rows, keys) = hydrate_units(db, units).await?;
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

async fn hydrate_units(
    db: &mut PgConnection,
    units: Vec<KeyedUnit>,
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
    let mut tickets = summary_many(db, &ticket_keys).await?;
    let mut triages = groups::triage_many(db, &triage_keys).await?;
    let mut rows = Vec::with_capacity(units.len());
    let mut keys = Vec::with_capacity(units.len());
    for unit in units {
        keys.push(unit.cursor.to_bytes()?);
        let entry = if let Some(task) = unit.id {
            let summary = tickets
                .remove(&(unit.project_id, task))
                .ok_or(Error::NotFound)?;
            json!({"kind": "ticket", "ticket": summary})
        } else {
            let triage_id = unit.group_id.ok_or(Error::Conflict)?;
            let triage = triages
                .remove(&(unit.project_id, triage_id))
                .ok_or(Error::NotFound)?;
            json!({"kind": "triage", "triage": triage})
        };
        rows.push(typed_row::<TicketUnit>(entry)?);
    }
    Ok((rows, keys))
}

async fn delta_page(
    db: &mut PgConnection,
    project_ids: &[&str],
    query: &ReadQuery,
    ids: &[&str],
) -> Result<PageRows, Error> {
    let summaries = summary_by_ids(db, project_ids, ids).await?;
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
    let epics = bounded_facets(db, ids, "epics").await?;
    let triages = bounded_facets(db, ids, "triages").await?;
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
    table: &str,
) -> Result<Vec<Value>, Error> {
    let query = format!(
        "SELECT jsonb_build_object('id',id,'project_id',project_id,'name',name)
        FROM checklist.{table} WHERE project_id=ANY($1::text[])
        ORDER BY storage_order LIMIT $2"
    );
    let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(query))
        .bind(ids)
        .bind(MAX_INLINE_FACETS as i64)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(typed_row::<Facet>).collect()
}

pub(crate) async fn triage_members(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    let ids: Vec<String> = sqlx::query_scalar(include_str!("tickets/triage_members.sql"))
        .bind(project)
        .bind(triage)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(&mut *db)
        .await?;
    let keys: Vec<(&str, &str)> = ids.iter().map(|id| (project, id.as_str())).collect();
    let mut map = summary_many(db, &keys).await?;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.push(
            map.remove(&(project.to_owned(), id))
                .ok_or(Error::NotFound)?,
        );
    }
    Ok(rows)
}

async fn summary_many(
    db: &mut PgConnection,
    keys: &[(&str, &str)],
) -> Result<HashMap<(String, String), Value>, Error> {
    let mut map = keyed_batch(
        db,
        keys,
        include_str!("tickets/summary_many.sql").to_owned(),
        Ok,
    )
    .await?;
    let mut src = sources::load_sources_many(db, keys).await?;
    for (k, row) in &mut map {
        if let Some(s) = src.remove(k) {
            row["source"] = s;
        }
        *row = typed_row::<TicketSummary>(std::mem::take(row))?;
    }
    Ok(map)
}

async fn summary_by_ids(
    db: &mut PgConnection,
    projects: &[&str],
    ids: &[&str],
) -> Result<Vec<Value>, Error> {
    if projects.is_empty() || ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Value> = sqlx::query_scalar(include_str!("tickets/summary_by_ids.sql"))
        .bind(projects)
        .bind(ids)
        .bind(MAX_ROWS as i64)
        .fetch_all(&mut *db)
        .await?;
    let keys: Vec<(&str, &str)> = rows
        .iter()
        .filter_map(|r| Some((r["project_id"].as_str()?, r["id"].as_str()?)))
        .collect();
    let mut src = sources::load_sources_many(db, &keys).await?;
    rows.into_iter()
        .map(|mut row| {
            let key = (
                row["project_id"].as_str().unwrap_or_default().to_owned(),
                row["id"].as_str().unwrap_or_default().to_owned(),
            );
            if let Some(s) = src.remove(&key) {
                row["source"] = s;
            }
            typed_row::<TicketSummary>(row)
        })
        .collect()
}

async fn summary(db: &mut PgConnection, p: &str, t: &str) -> Result<Value, Error> {
    summary_many(db, &[(p, t)])
        .await?
        .remove(&(p.to_owned(), t.to_owned()))
        .ok_or(Error::NotFound)
}

pub async fn detail(db: &mut PgConnection, p: &str, t: &str) -> Result<Value, Error> {
    let summary = summary(db, p, t).await?;
    let (brief, acceptance, evidence): (String, Value, Option<Value>) =
        sqlx::query_as(include_str!("tickets/detail.sql"))
            .bind(p)
            .bind(t)
            .fetch_one(&mut *db)
            .await?;
    let closed = summary["archived"] == true
        || matches!(
            summary["status_category"].as_str(),
            Some("done" | "canceled")
        );
    let mut payload =
        json!({"summary": summary, "brief": brief, "acceptance": acceptance, "evidence": evidence});
    sources::attach_detail_integrations(db, p, t, closed, &mut payload).await?;
    detail_envelope::<TicketDetail>(payload)
}
