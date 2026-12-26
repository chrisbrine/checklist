use super::*;

pub(in crate::browser::rich) async fn section(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Vec<Value>, Error> {
    use ReadKind::*;
    let statement = match scope.kind {
        Attempts => include_str!("sections_attempts.sql"),
        Review => include_str!("sections_review.sql"),
        Relations => include_str!("sections_relations.sql"),
        Attachments => include_str!("sections_attachments.sql"),
        _ => return Err(Error::InvalidInput),
    };
    let rows = pages::ticket_rows(db, scope, window, statement).await?;
    rows.into_iter()
        .map(|row| match scope.kind {
            Attempts => typed!(Attempt, row),
            Review => typed!(ReviewRow, row),
            Relations => typed!(Relation, row),
            Attachments => typed!(Attachment, row),
            _ => Err(Error::InvalidInput),
        })
        .collect()
}
