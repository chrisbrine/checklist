use crate::{
    PageWindow,
    facets::{ticket_rows, typed_row},
};
use checklist_domain::protocol::{
    ReadKind,
    dto::{Attachment, Attempt, Relation, ReviewRow},
};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

pub async fn section(
    db: &mut PgConnection,
    kind: ReadKind,
    project: &str,
    task: &str,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    use ReadKind::*;
    let statement = match kind {
        Attempts => include_str!("sections_attempts.sql"),
        Review => include_str!("sections_review.sql"),
        Relations => include_str!("sections_relations.sql"),
        Attachments => include_str!("sections_attachments.sql"),
        _ => return Err(Error::InvalidInput),
    };
    let rows = ticket_rows(db, project, task, window, statement).await?;
    rows.into_iter()
        .map(|row| match kind {
            Attempts => typed_row::<Attempt>(row),
            Review => typed_row::<ReviewRow>(row),
            Relations => typed_row::<Relation>(row),
            Attachments => typed_row::<Attachment>(row),
            _ => Err(Error::InvalidInput),
        })
        .collect()
}
