use super::sources;
use crate::{PageWindow, ReaderRights, facets::typed_row};
use checklist_domain::protocol::{MAX_ROWS, dto::TicketSummary};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::HashMap;

const SUMMARY_MANY_SQL: &str = concat!(
    "SELECT t.project_id, t.id, ",
    include_str!("summary_select.sql"),
    include_str!("../../../checklist-store-core/src/readable_request.sql"),
    include_str!("summary_select_tail.sql"),
    " FROM unnest($1::text[], $2::text[]) WITH ORDINALITY AS req(project_id, id, ord)
      JOIN checklist.tickets t ON (t.project_id, t.id) = (req.project_id, req.id) ",
    include_str!("summary_joins.sql"),
    " WHERE NOT t.purged ORDER BY req.ord"
);

const SUMMARY_BY_IDS_SQL: &str = concat!(
    "SELECT ",
    include_str!("summary_select.sql"),
    include_str!("../../../checklist-store-core/src/readable_request.sql"),
    include_str!("summary_select_tail.sql"),
    " FROM unnest($2::text[]) WITH ORDINALITY AS req(id, ord)
      JOIN checklist.tickets t ON t.project_id = ANY($1::text[]) AND t.id = req.id ",
    include_str!("summary_joins.sql"),
    " WHERE NOT t.purged AND t.trashed = $6 ORDER BY req.ord, t.project_id LIMIT $5"
);

pub(crate) async fn triage_members(
    db: &mut PgConnection,
    project: &str,
    triage: &str,
    window: &PageWindow,
    rights: ReaderRights<'_>,
) -> Result<Vec<Value>, Error> {
    let ids: Vec<String> = sqlx::query_scalar(include_str!("triage_members.sql"))
        .bind(project)
        .bind(triage)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(&mut *db)
        .await?;
    let keys: Vec<(&str, &str)> = ids.iter().map(|id| (project, id.as_str())).collect();
    let mut map = summary_many(db, &keys, rights).await?;
    let mut rows = Vec::with_capacity(ids.len());
    for id in ids {
        rows.push(
            map.remove(&(project.to_owned(), id))
                .ok_or(Error::NotFound)?,
        );
    }
    Ok(rows)
}

pub(super) async fn summary_many(
    db: &mut PgConnection,
    keys: &[(&str, &str)],
    rights: ReaderRights<'_>,
) -> Result<HashMap<(String, String), Value>, Error> {
    if keys.is_empty() {
        return Ok(HashMap::new());
    }
    let (projects, ids): (Vec<&str>, Vec<&str>) = keys.iter().copied().unzip();
    let rows: Vec<(String, String, Value)> = sqlx::query_as(SUMMARY_MANY_SQL)
        .bind(&projects)
        .bind(&ids)
        .bind(rights.needs_you_projects)
        .bind(rights.is_owner)
        .fetch_all(&mut *db)
        .await?;
    let mut src = sources::load_sources_many(db, keys).await?;
    let mut map = HashMap::with_capacity(rows.len());
    for (p, id, mut row) in rows {
        let key = (p, id);
        if row["trashed"] != true
            && let Some(s) = src.remove(&key)
        {
            row["source"] = s;
        }
        map.insert(key, typed_row::<TicketSummary>(row)?);
    }
    Ok(map)
}

pub(super) async fn summary_by_ids(
    db: &mut PgConnection,
    projects: &[&str],
    ids: &[&str],
    rights: ReaderRights<'_>,
    trash_surface: bool,
) -> Result<Vec<Value>, Error> {
    if projects.is_empty() || ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows: Vec<Value> = sqlx::query_scalar(SUMMARY_BY_IDS_SQL)
        .bind(projects)
        .bind(ids)
        .bind(rights.needs_you_projects)
        .bind(rights.is_owner)
        .bind(MAX_ROWS as i64)
        .bind(trash_surface)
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
            if row["trashed"] != true
                && let Some(s) = src.remove(&key)
            {
                row["source"] = s;
            }
            typed_row::<TicketSummary>(row)
        })
        .collect()
}

pub(super) async fn summary(
    db: &mut PgConnection,
    p: &str,
    t: &str,
    rights: ReaderRights<'_>,
) -> Result<Value, Error> {
    summary_many(db, &[(p, t)], rights)
        .await?
        .remove(&(p.to_owned(), t.to_owned()))
        .ok_or(Error::NotFound)
}
