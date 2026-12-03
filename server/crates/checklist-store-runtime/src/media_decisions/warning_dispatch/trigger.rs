use super::*;

pub(super) async fn apply_terminal_trigger(
    db: &mut sqlx::PgConnection,
    lease: &Lease,
    notes: &impl TerminalMediaNotes,
    project: &str,
    cutoff: time::OffsetDateTime,
    plan: Value,
) -> Result<(Vec<crate::events::EventDraft>, bool), Error> {
    let mut trigger: Trigger = serde_json::from_value(plan).map_err(|_| Error::Conflict)?;
    let (events, complete) = trigger
        .step(db, project, cutoff, notes, &lease.target_id)
        .await
        .map_err(media_error)?;
    sqlx::query(
        "UPDATE checklist.internal_receipts SET state=$2,revision=revision+1,details=$3
                 WHERE id=$1",
    )
    .bind(&lease.target_id)
    .bind(if complete { "complete" } else { "pending" })
    .bind(json!(trigger))
    .execute(&mut *db)
    .await?;
    if complete {
        finish_lease(db, lease).await?;
    } else {
        release_terminal_lease(db, lease).await?;
    }
    Ok((events, !complete))
}

async fn release_terminal_lease(db: &mut sqlx::PgConnection, lease: &Lease) -> Result<(), Error> {
    let released = sqlx::query(
        "UPDATE checklist.worker_jobs SET state='ready',lease_owner=NULL,lease_until=NULL,
                        available_at=clock_timestamp(),attempt_count=0,last_error_code=NULL
                     WHERE id=$1 AND lease_epoch=$2 AND lease_until>clock_timestamp()",
    )
    .bind(lease.id())
    .bind(lease.epoch())
    .execute(db)
    .await?;
    if released.rows_affected() != 1 {
        return Err(Error::LeaseLost);
    }

    Ok(())
}
