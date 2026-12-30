use super::publish_job;
use crate::journal::preparation::check_history_fence;
use crate::journal::storage::insert_head;
use crate::journal::{Context, head};
use crate::{
    Fault, Plan, advance_removal, capture, history, metadata, projection, remove_records, rule,
    status, store_items, tombstone,
};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

async fn apply_direct_captures(
    db: &mut PgConnection,
    project: &str,
    plan: &Plan,
) -> Result<Vec<Value>, Fault> {
    let split = plan
        .capture
        .records
        .partition_point(|row| row.family == capture::Family::Hold);
    let (holds, tail) = plan.capture.records.split_at(split);
    capture::apply_records(db, project, holds).await?;
    let kept = capture::apply_attachments(db, project, &plan.round_id, &plan.capture.attachments)
        .await?
        .into_iter()
        .map(|(_, value)| value)
        .collect::<Vec<_>>();
    capture::apply_records(db, project, tail).await?;
    Ok(kept)
}

async fn apply_direct(
    db: &mut PgConnection,
    context: &Context<'_>,
    plan: &Plan,
) -> Result<Vec<Value>, Fault> {
    let project = context.project;
    if head(db, project, context.round()?).await?.is_some() {
        return Err(Error::Conflict.into());
    }
    check_history_fence(db, context, plan, false).await?;
    let retired = history::retire_step(db, project, &plan.history.entries, None).await?;
    if retired != plan.history.len() {
        return Err(rule("CLEANUP_INVENTORY_LIMIT"));
    }
    advance_removal(db, project).await?;
    let kept = apply_direct_captures(db, project, plan).await?;
    let rows = plan
        .owned
        .iter()
        .filter(|row| row.id != plan.round_id)
        .cloned()
        .collect::<Vec<_>>();
    remove_records(db, project, &rows).await?;
    tombstone(db, project, &plan.round_id).await?;
    Ok(kept)
}

pub(super) async fn finalize_direct(
    db: &mut PgConnection,
    context: &Context<'_>,
    plan: &Plan,
) -> Result<Value, Fault> {
    let project = context.project;
    let kept = apply_direct(db, context, plan).await?;
    insert_head(db, context, plan).await?;
    let job = head(db, project, context.round()?)
        .await?
        .ok_or(Error::Conflict)?;
    if let Some(generation) = &job.generation {
        store_items(db, project, &job.id, generation, 0, &plan.files).await?;
    }
    let mut data = metadata(
        project,
        context.auth,
        context.args,
        plan,
        &job.id,
        context.elapsed,
    );
    data["kept_attachments"] = json!(kept);
    publish_job(db, project, &job, &mut data).await?;
    data["files"] = json!(
        plan.files
            .iter()
            .map(|object| {
                let reason = object.reason.as_deref().unwrap_or("pending_cleanup");
                projection(&object.representation, status(reason), reason)
            })
            .collect::<Vec<_>>()
    );
    Ok(data)
}
