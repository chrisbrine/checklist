use checklist_store_admission::{
    AdmissionStore,
    queues::{FailureDisposition, WorkerLane, lock_lease},
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::maintenance::{
    Sweep, automatic_clear, load_sweep, newest_backup_proof, save_sweep,
};
use checklist_store_records_service::retention_records::{
    closed_turn, closed_turn_bound, due_tickets, requeue_backup_waiters, retire_cleanup_previews,
};
use uuid::Uuid;

const CLOSED_EVIDENCE: &str = "closed_evidence";

pub fn recheck_retention_object<'db>(
    db: &'db mut sqlx::PgConnection,
    receipt: &'db str,
    item: &'db checklist_object_recovery::cleanup::ExactItem,
    own: Option<Uuid>,
) -> futures_util::future::BoxFuture<
    'db,
    Result<Option<&'static str>, checklist_object_recovery::cleanup::Error>,
> {
    Box::pin(async move {
        use checklist_object_recovery::cleanup::Error as ObjectError;
        let project = &item.project_id;
        let object = item.object_id;
        let result = match item.cause.as_str() {
            "media_round_delete" => {
                checklist_store_media_decisions::recheck_round_item(
                    db, project, receipt, object, own,
                )
                .await
            }
            "archive" | "archive_cleanup" => {
                checklist_store_retention::retention_records::recheck_exact_item(
                    db, project, receipt, object, own, true,
                )
                .await
            }
            _ => {
                checklist_store_retention::retention_records::recheck_exact_item(
                    db, project, receipt, object, own, false,
                )
                .await
            }
        };
        match result {
            Ok(_) => Ok(None),
            Err(Error::CleanupBackupRequired) => Ok(Some("backup_required")),
            Err(Error::NotFound | Error::RetentionUnproved) => Ok(Some("eligibility_changed")),
            Err(_) => Err(ObjectError::Unproved),
        }
    })
}

pub async fn automatic_clear_turn(
    primary: &Primary,
    after: &mut Option<(String, String)>,
) -> Result<(), Error> {
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    if automatic_clear(&mut tx, after).await? {
        tx.commit().await?;
    }
    Ok(())
}

pub async fn rearm_backup_waiters(primary: &Primary) -> Result<(), Error> {
    let (mut db, _) = primary.begin(Lane::Snapshot).await?;
    let newest = newest_backup_proof(&mut db).await?;
    db.commit().await?;
    if let Some(newest) = newest {
        requeue_backup_waiters(primary, newest, 16).await?;
    }
    Ok(())
}

/// One exact close wake. Slow or held tickets leave room for other jobs.
pub async fn closed_evidence_turn(
    primary: &Primary,
    admission: &AdmissionStore,
    owner: Uuid,
) -> Result<(), Error> {
    let lane = WorkerLane {
        kind: CLOSED_EVIDENCE,
        machine_id: None,
        owner,
    };
    let Some(lease) = admission.claim_jobs(&lane, 1).await?.into_iter().next() else {
        return Ok(());
    };
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    let job = lock_lease(&mut tx, primary.identity(), &lease).await?;
    tx.commit().await?;
    let project = job.project_id.ok_or(Error::Conflict)?;
    match closed_turn_bound(primary, &project, &job.target_id, Some(&lease)).await {
        Ok(_) => admission.complete_job(&lease).await,
        Err(Error::LeaseLost) => Err(Error::LeaseLost),
        Err(error) => {
            admission
                .fail_job(&lease, error.code(), FailureDisposition::SafeRetry)
                .await?;
            Err(error)
        }
    }
}

/// Run four due tickets or one stale-preview page. Persist the last
/// inspected position so a retained item does not starve later projects.
pub async fn retention_scan_turn(primary: &Primary) -> Result<(), Error> {
    let (mut read, _) = primary.begin(Lane::Snapshot).await?;
    let mut next = load_sweep(&mut read).await?;
    let Some(project) = next.project.clone() else {
        return Ok(());
    };
    read.commit().await?;
    let (finished_project, failure) = if !next.tickets_complete {
        (false, scan_due_tickets(primary, &project, &mut next).await?)
    } else {
        scan_previews(primary, &project, &mut next).await
    };
    let (mut write, _) = primary.begin(Lane::Write).await?;
    save_sweep(
        &mut write,
        next,
        finished_project.then_some(project.as_str()),
    )
    .await?;
    write.commit().await?;
    failure.map_or(Ok(()), Err)
}

fn is_lock_contention(error: &Error) -> bool {
    matches!(error.sqlstate(), Some("55P03" | "57014"))
}

async fn scan_due_tickets(
    primary: &Primary,
    project: &str,
    next: &mut Sweep,
) -> Result<Option<Error>, Error> {
    let due = due_tickets(primary, project, next.ticket.as_deref()).await?;
    next.tickets_complete = due.len() <= 4;
    let mut failure = None;
    for ticket in due.into_iter().take(4) {
        if let Err(error) = closed_turn(primary, project, &ticket.id).await {
            if is_lock_contention(&error) {
                next.tickets_complete = false;
                return Ok(Some(error));
            }
            failure = Some(error);
        }
        next.ticket = Some(ticket.id);
    }
    Ok(failure)
}

async fn scan_previews(
    primary: &Primary,
    project: &str,
    next: &mut Sweep,
) -> (bool, Option<Error>) {
    match retire_cleanup_previews(primary, project, next.preview.as_deref()).await {
        Ok((_, cursor)) => {
            next.preview = cursor;
            (next.preview.is_none(), None)
        }
        Err(error) if is_lock_contention(&error) => (false, Some(error)),
        Err(error) => {
            next.preview = None;
            (true, Some(error))
        }
    }
}
