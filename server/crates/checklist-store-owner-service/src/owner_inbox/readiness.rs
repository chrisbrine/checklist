use checklist_store_core::Error;
use checklist_store_media_authoring as media;
use sqlx::PgConnection;

/// Share the native evaluator with browser readers within their scoped transaction.
pub const DRAFT_READINESS: checklist_store_core::DraftReadiness =
    |db, project, round, item| Box::pin(retained_draft_ready(db, project, round, item));

/// Evaluate a retained Needs You draft whose indexed readiness is inconclusive.
pub(super) async fn retained_draft_ready(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    item: &str,
) -> Result<bool, Error> {
    let round = media::get_record(db, project, media::ROUND, round)
        .await
        .map_err(media_error)?;
    let (definition, context) = media::rounds::parts(db, &round)
        .await
        .map_err(media_error)?;
    if definition.body["schema"]["layout"]["review_in_draft"] != true {
        return Ok(false);
    }
    let item = media::get_record(db, project, media::ITEM, item)
        .await
        .map_err(media_error)?;
    let target = media::rounds::draft_target(db, &item)
        .await
        .map_err(media_error)?;
    Ok(
        media::rounds::preview(db, &item, &target, &definition, &context)
            .await
            .map_err(media_error)?["publication_ready"]
            == true,
    )
}

fn media_error(fault: media::Fault) -> Error {
    match fault {
        media::Fault::Auth(error) => error.into(),
        media::Fault::Rule(_, _) => Error::Conflict,
    }
}
