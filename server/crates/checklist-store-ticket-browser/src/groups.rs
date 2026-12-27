use crate::{
    PageRows, PageWindow,
    facets::{keyed_batch, typed_row},
    tickets,
};
use checklist_domain::protocol::{
    ReadKind,
    dto::{Epic, Triage},
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;

pub async fn page(
    db: &mut PgConnection,
    kind: ReadKind,
    project: &str,
    object: Option<&str>,
    window: &PageWindow,
) -> Result<PageRows, Error> {
    match (kind, object) {
        (ReadKind::Epics, _) => epics(db, project, window).await.map(Into::into),
        (ReadKind::Triages, Some(id)) => {
            let triage = triage(db, project, id).await?;
            let rows = tickets::triage_members(db, project, id, window).await?;
            Ok(PageRows {
                rows,
                metadata: json!({"triage": triage}),
                keys: None,
            })
        }
        (ReadKind::Triages, None) => triage_rows(db, project, None, window).await.map(Into::into),
        _ => Err(Error::InvalidInput),
    }
}

async fn epics(
    db: &mut PgConnection,
    project: &str,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(include_str!("groups/projects_epics.sql"))
        .bind(project)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(typed_row::<Epic>).collect()
}

pub(crate) async fn triage(db: &mut PgConnection, project: &str, id: &str) -> Result<Value, Error> {
    triage_rows(
        db,
        project,
        Some(id),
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
    keyed_batch(
        db,
        keys,
        include_str!("groups/projects_triage_many.sql").to_owned(),
        typed_row::<Triage>,
    )
    .await
}

async fn triage_rows(
    db: &mut PgConnection,
    project: &str,
    id: Option<&str>,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(include_str!("groups/projects_triage_rows.sql"))
        .bind(project)
        .bind(id)
        .bind(window.fetch())
        .bind(window.offset)
        .fetch_all(db)
        .await?;
    rows.into_iter().map(typed_row::<Triage>).collect()
}
