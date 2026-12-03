use super::super::{Fault, Plan, advance_removal, capture, fence, history, media, store_items};
use super::finalization::with_timings;
use super::storage::{load, page, remove_items, reset_head, reset_page, stage, staged};
use super::{Context, Cursor, Job, Phase, Step};
use checklist_store_core::Error;
use sqlx::PgConnection;

pub(super) async fn advance(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &mut Job,
    cursor: &mut Cursor,
    plan: Option<&Plan>,
) -> Result<Option<Step>, Fault> {
    let project = context.project;
    match cursor.phase {
        Phase::Reset => {
            if reset_page(db, &job.id).await? {
                reset_head(db, context, job, plan.ok_or(Error::Conflict)?).await?;
                cursor.next(Phase::Files);
            }
        }
        Phase::Recovery => {
            let plan = plan.ok_or(Error::Conflict)?;
            if plan.import_pending {
                if capture::waiting_import(db, project, &plan.capture.import_ids()).await? {
                    return Ok(Some(Step::Waiting("media_import_recovery")));
                }
                return Ok(Some(Step::Refresh));
            }
            cursor.next(Phase::Reset);
        }
        Phase::Files => stage_files(db, project, job, cursor, plan.ok_or(Error::Conflict)?).await?,
        Phase::Records | Phase::Attachments | Phase::Captures | Phase::History => {
            stage_inventory(db, job, cursor, plan.ok_or(Error::Conflict)?).await?;
        }
        Phase::Retire => retire(db, project, job, cursor, plan).await?,
        Phase::Visibility => {
            mark_deleting(db, context, job, plan.ok_or(Error::Conflict)?).await?;
            cursor.next(Phase::Strip);
        }
        _ => return Err(Error::Conflict.into()),
    }
    Ok(None)
}

async fn stage_inventory(
    db: &mut PgConnection,
    job: &Job,
    cursor: &mut Cursor,
    plan: &Plan,
) -> Result<(), Fault> {
    match cursor.phase {
        Phase::Records => {
            stage(
                db,
                &job.id,
                "delete_records",
                cursor,
                &plan.owned,
                Phase::Attachments,
            )
            .await?
        }
        Phase::Attachments => {
            stage(
                db,
                &job.id,
                "delete_attachments",
                cursor,
                &plan.capture.attachments,
                Phase::Captures,
            )
            .await?
        }
        Phase::Captures => {
            stage(
                db,
                &job.id,
                "delete_captures",
                cursor,
                &plan.capture.records,
                Phase::History,
            )
            .await?
        }
        Phase::History => {
            stage(
                db,
                &job.id,
                "delete_history",
                cursor,
                &plan.history.entries,
                Phase::Retire,
            )
            .await?
        }
        _ => return Err(Error::Conflict.into()),
    }
    Ok(())
}

async fn stage_files(
    db: &mut PgConnection,
    project: &str,
    job: &Job,
    cursor: &mut Cursor,
    plan: &Plan,
) -> Result<(), Fault> {
    let rows = page(&plan.files, cursor.offset);
    if !rows.is_empty() {
        store_items(
            db,
            project,
            &job.id,
            job.generation.as_deref().ok_or(Error::Conflict)?,
            cursor.offset as i64,
            rows,
        )
        .await?;
    }
    staged(cursor, rows.len(), plan.files.len(), Phase::Records);
    Ok(())
}

async fn retire(
    db: &mut PgConnection,
    project: &str,
    job: &Job,
    cursor: &mut Cursor,
    plan: Option<&Plan>,
) -> Result<(), Fault> {
    let rows = load(db, &job.id, "delete_history", cursor.offset, 1_024).await?;
    if rows.is_empty() {
        let plan = plan.ok_or(Error::Conflict)?;
        cursor.next(if plan.import_pending {
            Phase::Recovery
        } else {
            Phase::Visibility
        });
        return Ok(());
    }
    let count = history::retire_step(db, project, &rows, Some(&job.id))
        .await
        .map_err(|error| with_timings(error, &job.details))?;
    remove_items(db, &job.id, "delete_history", cursor.offset, count).await?;
    cursor.offset += count;
    Ok(())
}

async fn mark_deleting(
    db: &mut PgConnection,
    context: &Context<'_>,
    job: &Job,
    plan: &Plan,
) -> Result<(), Fault> {
    let project = context.project;
    fence(db, project, plan, context.elapsed).await?;
    let current = history::plan(
        db,
        project,
        &plan.history_members(),
        &context.auth.principal,
        context.command,
        &[],
    )
    .await;
    match current {
        Ok(current) if current.len() == 0 => {}
        Ok(_) | Err(Fault::Rule(_, _)) => {
            return Err(plan.changed("history", media::ROUND, &plan.round_id, context.elapsed));
        }
        Err(error) => return Err(error),
    }
    sqlx::query(
        "UPDATE checklist.media_records SET state='deleting'
                 WHERE project_id=$1 AND id=$2 AND family='media_round'",
    )
    .bind(project)
    .bind(&job.round)
    .execute(&mut *db)
    .await?;
    sqlx::query("UPDATE checklist.storage_jobs SET state='deleting' WHERE id=$1")
        .bind(&job.id)
        .execute(&mut *db)
        .await?;
    advance_removal(db, project).await?;
    sqlx::query(
        "UPDATE checklist.operations SET captured_removal_epoch=
                 (SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$2) WHERE id=$1",
    ).bind(context.operation).bind(project).execute(&mut *db).await?;
    Ok(())
}
