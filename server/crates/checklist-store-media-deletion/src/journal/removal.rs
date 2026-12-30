use super::super::{Fault, Owned, capture, records, remove_records, strip_records};
use super::finalization::{
    first_ordinal, recheck_records, recheck_references, record_removals, with_timings,
};
use super::storage::{insert_items, load, remove_items};
use super::{Context, Cursor, Job, PAGE, Phase};
use sqlx::PgConnection;

async fn load_delete_records(
    db: &mut PgConnection,
    job: &Job,
    cursor: &Cursor,
) -> Result<Vec<Owned>, Fault> {
    load(db, &job.id, "delete_records", cursor.offset, PAGE).await
}

async fn advance_delete_records(
    db: &mut PgConnection,
    job: &Job,
    cursor: &mut Cursor,
    count: usize,
) -> Result<(), Fault> {
    remove_items(db, &job.id, "delete_records", cursor.offset, count).await?;
    cursor.offset += count;
    Ok(())
}

async fn recheck_and_ids<'a>(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    rows: &'a [Owned],
) -> Result<Vec<&'a str>, Fault> {
    recheck_records(db, context, job, rows).await?;
    Ok(rows.iter().map(|row| row.id.as_str()).collect())
}

pub(super) async fn strip(db: &mut PgConnection, context: &Context<'_>, job: &Job, cursor: &mut Cursor) -> Result<(), Fault> {
    let rows = load_delete_records(db, job, cursor).await?;
    if rows.is_empty() {
        cursor.next(Phase::Holds);
        return Ok(());
    }
    let ids = recheck_and_ids(db, context, job, &rows).await?;
    strip_records(db, context.project, &rows).await?;
    let shells = records(db, context.project, &job.round, Some(&ids)).await?;
    let start = cursor.offset;
    advance_delete_records(db, job, cursor, rows.len()).await?;
    insert_items(db, &job.id, "delete_records", start, &shells).await
}

pub(super) async fn captures(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    cursor: &mut Cursor,
) -> Result<(), Fault> {
    let project = context.project;
    let holds = matches!(cursor.phase, Phase::Holds);
    let mut rows: Vec<capture::Record> =
        load(db, &job.id, "delete_captures", cursor.offset, PAGE).await?;
    if holds {
        rows.truncate(
            rows.iter()
                .take_while(|row| row.family == capture::Family::Hold)
                .count(),
        );
    }
    if rows.is_empty() {
        // Import/owner ordinals begin after the holds.
        if holds {
            cursor.next(Phase::Detach);
        } else {
            cursor.next(Phase::Remove);
        }
    } else {
        let ids = rows.iter().map(|row| row.id.as_str()).collect::<Vec<_>>();
        recheck_references(db, context, job, Some(&ids)).await?;
        capture::apply_records(db, project, &rows)
            .await
            .map_err(|error| with_timings(error, &job.details))?;
        remove_items(db, &job.id, "delete_captures", cursor.offset, rows.len()).await?;
        cursor.offset += rows.len();
        let members = rows
            .iter()
            .map(|row| (row.id.as_str(), row.record_type()))
            .collect::<Vec<_>>();
        record_removals(db, job, &members).await?;
    }
    Ok(())
}

pub(super) async fn detach(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    cursor: &mut Cursor,
) -> Result<(), Fault> {
    let project = context.project;
    let rows: Vec<capture::Attachment> =
        load(db, &job.id, "delete_attachments", cursor.offset, PAGE).await?;
    if rows.is_empty() {
        cursor.phase = Phase::CaptureTail;
        cursor.offset = first_ordinal(db, &job.id, "delete_captures").await?;
    } else {
        let ids = rows
            .iter()
            .filter(|row| row.task_id.is_none() && !row.borrowed)
            .map(|row| row.id.as_str())
            .collect::<Vec<_>>();
        let mut targets = ids.clone();
        targets.extend(rows.iter().filter_map(|row| row.reciprocal.as_deref()));
        recheck_references(db, context, job, Some(&targets)).await?;
        let kept = capture::apply_attachments(db, project, &job.round, &rows)
            .await
            .map_err(|error| with_timings(error, &job.details))?;
        for (relative, entry) in kept {
            insert_items(
                db,
                &job.id,
                "kept_attachments",
                cursor.offset + relative,
                &[entry],
            )
            .await?;
        }
        remove_items(db, &job.id, "delete_attachments", cursor.offset, rows.len()).await?;
        cursor.offset += rows.len();
        let members = ids.iter().map(|id| (*id, "attachment")).collect::<Vec<_>>();
        record_removals(db, job, &members).await?;
    }
    Ok(())
}

pub(super) async fn remove(db: &mut PgConnection, context: &Context<'_>, job: &Job, cursor: &mut Cursor) -> Result<(), Fault> {
    let to_remove: Vec<_> = load_delete_records(db, job, cursor)
        .await?
        .into_iter()
        .take_while(|row| row.id != job.round)
        .collect();
    if to_remove.is_empty() {
        cursor.phase = Phase::Publish;
        return Ok(());
    }
    let ids = recheck_and_ids(db, context, job, &to_remove).await?;
    recheck_references(db, context, job, Some(&ids)).await?;
    remove_records(db, context.project, &to_remove).await?;
    advance_delete_records(db, job, cursor, to_remove.len()).await?;
    let members = to_remove
        .iter()
        .map(|row| (row.id.as_str(), row.family.as_str()))
        .collect::<Vec<_>>();
    record_removals(db, job, &members).await
}
