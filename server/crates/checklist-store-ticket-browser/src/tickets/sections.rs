use crate::{
    PageWindow, ReaderRights,
    facets::{ticket_rows, typed_row},
};
use checklist_domain::protocol::{
    ReadKind, ReadQuery,
    dto::{Attachment, Attempt, Relation, ReviewRow},
};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

pub struct SectionRequest<'a> {
    pub kind: ReadKind,
    pub project: &'a str,
    pub task: &'a str,
    pub query: &'a ReadQuery,
}

pub async fn section(
    db: &mut PgConnection,
    req: &SectionRequest<'_>,
    window: &PageWindow,
    rights: ReaderRights<'_>,
) -> Result<Vec<Value>, Error> {
    let rows = fetch_rows(db, req, window, rights).await?;
    rows.into_iter()
        .map(|row| decode_row(req.kind, row))
        .collect()
}

async fn fetch_rows(
    db: &mut PgConnection,
    req: &SectionRequest<'_>,
    window: &PageWindow,
    rights: ReaderRights<'_>,
) -> Result<Vec<Value>, Error> {
    use ReadKind::*;
    match req.kind {
        Attempts => {
            ticket_rows(
                db,
                req.project,
                req.task,
                window,
                include_str!("sections_attempts.sql"),
            )
            .await
        }
        Relations => {
            ticket_rows(
                db,
                req.project,
                req.task,
                window,
                include_str!("sections_relations.sql"),
            )
            .await
        }
        Review => review_rows(db, req.project, req.task, window, rights.can_read_agents).await,
        Attachments => {
            attachment_rows(db, req.project, req.task, window, req.query.has("more")).await
        }
        _ => Err(Error::InvalidInput),
    }
}

fn decode_row(kind: ReadKind, row: Value) -> Result<Value, Error> {
    use ReadKind::*;
    match kind {
        Attempts => typed_row::<Attempt>(row),
        Review => typed_row::<ReviewRow>(row),
        Relations => typed_row::<Relation>(row),
        Attachments => typed_row::<Attachment>(row),
        _ => Err(Error::InvalidInput),
    }
}

async fn review_rows(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    window: &PageWindow,
    can_read_agents: bool,
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(include_str!("sections_review.sql"))
        .bind(project)
        .bind(task)
        .bind(window.fetch())
        .bind(window.offset)
        .bind(can_read_agents)
        .fetch_all(db)
        .await?)
}

async fn attachment_rows(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    window: &PageWindow,
    more: bool,
) -> Result<Vec<Value>, Error> {
    Ok(sqlx::query_scalar(include_str!("sections_attachments.sql"))
        .bind(project)
        .bind(task)
        .bind(window.fetch())
        .bind(window.offset)
        .bind(more)
        .fetch_all(db)
        .await?)
}
