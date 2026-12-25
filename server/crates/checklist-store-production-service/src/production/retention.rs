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
use std::ops::ControlFlow;
use uuid::Uuid;

pub const CLOSED_EVIDENCE: &str = "closed_evidence";

pub fn recheck_retention_object<'db>(
    db: &'db mut sqlx::PgConnection,
    receipt: &'db str,
    item: &'db checklist_object_recovery::cleanup::ExactItem,
    phase: checklist_object_recovery::cleanup::RecheckCall<'db>,
) -> futures_util::future::BoxFuture<
    'db,
    Result<Option<&'static str>, checklist_object_recovery::cleanup::Error>,
> {
    Box::pin(async move {
        use checklist_object_recovery::cleanup::RecheckCall;
        match phase {
            RecheckCall::Prescan(slot) => {
                *slot = prescan_retention_object(db, receipt, item).await?;
                Ok(None)
            }
            RecheckCall::Fenced(own_intent, prescan) => {
                fenced_retention_object(db, receipt, item, own_intent, prescan).await
            }
        }
    })
}

async fn prescan_retention_object(
    db: &mut sqlx::PgConnection,
    receipt: &str,
    item: &checklist_object_recovery::cleanup::ExactItem,
) -> Result<
    Option<checklist_object_recovery::cleanup::ExactPrescan>,
    checklist_object_recovery::cleanup::Error,
> {
    use checklist_object_recovery::cleanup::{Error as ObjectError, ExactPrescan};
    if item.cause == "media_round_delete" {
        return Ok(None);
    }
    let archive = matches!(item.cause.as_str(), "archive" | "archive_cleanup");
    let scan = checklist_store_retention::retention_records::prescan_recheck(
        db,
        &item.project_id,
        receipt,
        item.object_id,
        archive,
    )
    .await
    .map_err(|_| ObjectError::Unproved)?;
    Ok(scan.map(|scan| Box::new(scan) as ExactPrescan))
}

async fn fenced_retention_object(
    db: &mut sqlx::PgConnection,
    receipt: &str,
    item: &checklist_object_recovery::cleanup::ExactItem,
    own: Option<Uuid>,
    prescan: Option<&(dyn std::any::Any + Send + Sync)>,
) -> Result<Option<&'static str>, checklist_object_recovery::cleanup::Error> {
    use checklist_object_recovery::cleanup::Error as ObjectError;
    use checklist_store_retention::retention_records::{ExactRecheck, RecheckScan};
    let project = &item.project_id;
    let object = item.object_id;
    let result = if item.cause == "media_round_delete" {
        checklist_store_media_decisions::recheck_round_item(db, project, receipt, object, own).await
    } else {
        let req = ExactRecheck {
            project,
            job: receipt,
            object,
            own_intent: own,
            archive: matches!(item.cause.as_str(), "archive" | "archive_cleanup"),
        };
        let scan = prescan.and_then(|value| value.downcast_ref::<RecheckScan>());
        checklist_store_retention::retention_records::recheck_exact_item(db, req, scan).await
    };
    match result {
        Ok(_) => Ok(None),
        Err(Error::CleanupBackupRequired) => Ok(Some("backup_required")),
        Err(Error::NotFound | Error::RetentionUnproved) => Ok(Some("eligibility_changed")),
        Err(_) => Err(ObjectError::Unproved),
    }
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

/// One exact close wake, true when claimed. Slow or held tickets leave room for other jobs.
pub async fn closed_evidence_turn(
    primary: &Primary,
    admission: &AdmissionStore,
    owner: Uuid,
) -> Result<bool, Error> {
    let lane = WorkerLane {
        kind: CLOSED_EVIDENCE,
        machine_id: None,
        owner,
    };
    let Some(lease) = admission.claim_jobs(&lane, 1).await?.into_iter().next() else {
        return Ok(false);
    };
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    let job = lock_lease(&mut tx, primary.identity(), &lease).await?;
    tx.commit().await?;
    let project = job.project_id.ok_or(Error::Conflict)?;
    match closed_turn_bound(primary, &project, &job.target_id, Some(&lease)).await {
        Ok(_) => admission.complete_job(&lease).await.map(|()| true),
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
pub fn retention_scan_turn<'a>(
    primary: &'a Primary,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), Error>> + Send + 'a>> {
    Box::pin(retention_scan_turn_inner(primary))
}

async fn retention_scan_turn_inner(primary: &Primary) -> Result<(), Error> {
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

/// Only a lock wait that ran out (55P03) is retried from the same position on
/// the next turn. A statement timeout (57014) or any other failure moves the
/// sweep past the item and is returned, so an item that always fails cannot
/// hold back the rest of the sweep.
fn retry_in_place(error: &Error) -> bool {
    error.sqlstate() == Some("55P03")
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
        let outcome = closed_turn(primary, project, &ticket.id).await.err();
        match settle_ticket(next, ticket.id, outcome) {
            ControlFlow::Break(error) => return Ok(Some(error)),
            ControlFlow::Continue(error) => failure = error.or(failure),
        }
    }
    Ok(failure)
}

/// Record one ticket's turn in the sweep. `Break` leaves the cursor before the
/// ticket so the next turn retries it.
fn settle_ticket(
    next: &mut Sweep,
    ticket: String,
    error: Option<Error>,
) -> ControlFlow<Error, Option<Error>> {
    match error {
        Some(error) if retry_in_place(&error) => {
            next.tickets_complete = false;
            ControlFlow::Break(error)
        }
        error => {
            next.ticket = Some(ticket);
            ControlFlow::Continue(error)
        }
    }
}

async fn scan_previews(
    primary: &Primary,
    project: &str,
    next: &mut Sweep,
) -> (bool, Option<Error>) {
    let outcome = retire_cleanup_previews(primary, project, next.preview.as_deref()).await;
    settle_previews(next, outcome.map(|(_, cursor)| cursor))
}

/// Record one preview page in the sweep. Returns whether the project is
/// finished and any failure. A failure that is not retried finishes the
/// project's previews for this round, as before.
fn settle_previews(
    next: &mut Sweep,
    outcome: Result<Option<String>, Error>,
) -> (bool, Option<Error>) {
    match outcome {
        Ok(cursor) => {
            next.preview = cursor;
            (next.preview.is_none(), None)
        }
        Err(error) if retry_in_place(&error) => (false, Some(error)),
        Err(error) => {
            next.preview = None;
            (true, Some(error))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::error::{DatabaseError, ErrorKind};
    use std::{borrow::Cow, error::Error as StdError, fmt};

    /// A PostgreSQL refusal that carries one SQLSTATE.
    #[derive(Debug)]
    struct Refusal(&'static str);

    impl fmt::Display for Refusal {
        fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            write!(formatter, "sweep fixture SQLSTATE {}", self.0)
        }
    }

    impl StdError for Refusal {}

    impl DatabaseError for Refusal {
        fn code(&self) -> Option<Cow<'_, str>> {
            Some(Cow::Borrowed(self.0))
        }

        fn message(&self) -> &str {
            "sweep fixture refusal"
        }

        fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
            self
        }

        fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
            self
        }

        fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
            self
        }

        fn kind(&self) -> ErrorKind {
            ErrorKind::Other
        }
    }

    const LOCK_TIMEOUT: &str = "55P03";
    const STATEMENT_TIMEOUT: &str = "57014";

    fn refused(code: &'static str) -> Error {
        Error::from(sqlx::Error::Database(Box::new(Refusal(code))))
    }

    fn sweep() -> Sweep {
        Sweep {
            project: Some("project".into()),
            ticket: Some("earlier".into()),
            preview: Some("page".into()),
            tickets_complete: true,
        }
    }

    fn state(error: Option<&Error>) -> Option<&str> {
        error.and_then(Error::sqlstate)
    }

    #[test]
    fn statement_timeout_moves_the_ticket_cursor_past_the_ticket() {
        let mut next = sweep();
        let flow = settle_ticket(&mut next, "slow".into(), Some(refused(STATEMENT_TIMEOUT)));
        let ControlFlow::Continue(failure) = flow else {
            panic!("a statement timeout must not hold the sweep on the ticket");
        };
        assert_eq!(state(failure.as_ref()), Some(STATEMENT_TIMEOUT));
        assert_eq!(next.ticket.as_deref(), Some("slow"));
        assert!(next.tickets_complete);
    }

    #[test]
    fn other_failures_and_success_move_the_ticket_cursor() {
        let mut next = sweep();
        let flow = settle_ticket(&mut next, "conflict".into(), Some(Error::Conflict));
        assert!(matches!(flow, ControlFlow::Continue(Some(Error::Conflict))));
        assert_eq!(next.ticket.as_deref(), Some("conflict"));
        let flow = settle_ticket(&mut next, "done".into(), None);
        assert!(matches!(flow, ControlFlow::Continue(None)));
        assert_eq!(next.ticket.as_deref(), Some("done"));
    }

    #[test]
    fn lock_timeout_keeps_the_ticket_for_the_next_turn() {
        let mut next = sweep();
        let flow = settle_ticket(&mut next, "held".into(), Some(refused(LOCK_TIMEOUT)));
        let ControlFlow::Break(failure) = flow else {
            panic!("a lock timeout must retry the ticket");
        };
        assert_eq!(failure.sqlstate(), Some(LOCK_TIMEOUT));
        assert_eq!(next.ticket.as_deref(), Some("earlier"));
        assert!(!next.tickets_complete);
    }

    #[test]
    fn statement_timeout_finishes_the_preview_pages() {
        let mut next = sweep();
        let (finished, failure) = settle_previews(&mut next, Err(refused(STATEMENT_TIMEOUT)));
        assert!(finished);
        assert_eq!(state(failure.as_ref()), Some(STATEMENT_TIMEOUT));
        assert_eq!(next.preview, None);
    }

    #[test]
    fn lock_timeout_keeps_the_preview_page() {
        let mut next = sweep();
        let (finished, failure) = settle_previews(&mut next, Err(refused(LOCK_TIMEOUT)));
        assert!(!finished);
        assert_eq!(state(failure.as_ref()), Some(LOCK_TIMEOUT));
        assert_eq!(next.preview.as_deref(), Some("page"));
    }
}
