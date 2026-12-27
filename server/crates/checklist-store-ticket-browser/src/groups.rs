use crate::{
    PageRows, PageWindow, ReaderRights,
    facets::{cap_status_counts, keyed_batch, typed_row},
    tickets,
};
use checklist_domain::protocol::{
    ReadKind, ReadQuery,
    dto::{Epic, Triage},
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

const TRIAGE_MANY_SQL: &str = concat!(
    "SELECT g.project_id, g.id, ",
    include_str!("groups/triage_projection.sql"),
    " FROM unnest($1::text[], $2::text[]) AS req(project_id, id)
      JOIN checklist.triages g ON (g.project_id, g.id) = (req.project_id, req.id) ",
    include_str!("groups/triage_joins.sql")
);

const TRIAGE_ROWS_SQL: &str = concat!(
    "SELECT ",
    include_str!("groups/triage_projection.sql"),
    " FROM checklist.triages g ",
    include_str!("groups/triage_joins.sql"),
    " WHERE g.project_id = $1
        AND ($2::text IS NULL OR g.id = $2)
        AND ($3::text IS NULL OR $3 = 'all'
             OR ($3 = 'current' AND NOT g.archived AND members.total > 0)
             OR ($3 = 'past' AND (g.archived OR members.total = 0)))
        AND ($4::text = '' OR strpos(
             casefold((g.key || ' ' || g.name || ' ' || COALESCE(g.details->>'purpose', '')) COLLATE \"pg_unicode_fast\"),
             casefold($4 COLLATE \"pg_unicode_fast\")) > 0)
      ORDER BY g.storage_order LIMIT $5 OFFSET $6"
);

pub struct GroupRequest<'a> {
    pub kind: ReadKind,
    pub project: &'a str,
    pub object: Option<&'a str>,
    pub query: &'a ReadQuery,
}

pub async fn page(
    db: &mut PgConnection,
    req: &GroupRequest<'_>,
    window: &PageWindow,
    rights: ReaderRights<'_>,
) -> Result<PageRows, Error> {
    match (req.kind, req.object) {
        (ReadKind::Epics, _) => epics(db, req.project, req.query, window)
            .await
            .map(Into::into),
        (ReadKind::Triages, Some(id)) => {
            let triage = triage(db, req.project, id).await?;
            let rows = tickets::triage_members(db, req.project, id, window, rights).await?;
            Ok(PageRows {
                rows,
                metadata: json!({"triage": triage}),
                keys: None,
            })
        }
        (ReadKind::Triages, None) => triage_rows(db, req.project, None, req.query, window)
            .await
            .map(Into::into),
        _ => Err(Error::InvalidInput),
    }
}

async fn epics(
    db: &mut PgConnection,
    project: &str,
    query: &ReadQuery,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    let epic_id = query.get("epic_id");
    let archived = query.get("archived").map(|v| v == "true");
    let text = query.get("text").unwrap_or_default().trim();
    let rows: Vec<Value> = sqlx::query_scalar(include_str!("groups/projects_epics.sql"))
        .bind(project)
        .bind(epic_id)
        .bind(archived)
        .bind(text)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(typed_row::<Epic>).collect()
}

pub(crate) async fn triage(
    db: &mut PgConnection,
    project: &str,
    id: &str,
) -> Result<Value, Error> {
    let empty = ReadQuery::default();
    triage_rows(
        db,
        project,
        Some(id),
        &empty,
        &PageWindow {
            limit: 1,
            offset: 0,
            cursor_bytes: None,
        },
    )
    .await?
    .pop()
    .ok_or(Error::NotFound)
}

pub(crate) async fn triage_many(
    db: &mut PgConnection,
    keys: &[(&str, &str)],
) -> Result<HashMap<(String, String), Value>, Error> {
    keyed_batch(db, keys, TRIAGE_MANY_SQL.to_owned(), finalize_triage_row).await
}

async fn triage_rows(
    db: &mut PgConnection,
    project: &str,
    id: Option<&str>,
    query: &ReadQuery,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    let state = query.get("state");
    let text = query.get("text").unwrap_or_default().trim();
    let rows: Vec<Value> = sqlx::query_scalar(TRIAGE_ROWS_SQL)
        .bind(project)
        .bind(id)
        .bind(state)
        .bind(text)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(finalize_triage_row).collect()
}

fn finalize_triage_row(mut row: Value) -> Result<Value, Error> {
    if let Some(raw_counts) = row.get_mut("status_counts").map(Value::take) {
        let capped = cap_status_counts(raw_counts)?;
        row["status_counts"] = json!(capped);
    }
    typed_row::<Triage>(row)
}
