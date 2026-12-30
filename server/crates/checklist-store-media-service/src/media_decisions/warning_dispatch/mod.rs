mod page;
mod trigger;

use checklist_store_admission::{
    AdmissionStore,
    queues::{FailureDisposition, Lease, WorkerLane, finish_lease, lock_lease},
};
use checklist_store_core::{Error, Lane, Primary, lock_project_work};
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_media_decisions::{
    Fault, TERMINAL_JOB_KIND as JOB_KIND, TERMINAL_PAGE_SIZE as PAGE_SIZE, TerminalMediaNotes,
    Trigger,
};
use serde_json::{Value, json};
use uuid::Uuid;

fn media_error(error: Fault) -> Error {
    match error {
        Fault::Auth(error) => error.into(),
        Fault::Rule(..) => Error::Conflict,
    }
}

pub async fn terminal_media_turn_with(
    primary: &Primary,
    admission: &AdmissionStore,
    owner: Uuid,
    notes: &impl TerminalMediaNotes,
) -> Result<bool, Error> {
    let lane = WorkerLane {
        kind: JOB_KIND,
        machine_id: None,
        owner,
    };
    let Some(lease) = admission.claim_jobs(&lane, 1).await?.into_iter().next() else {
        return Ok(false);
    };
    let result = dispatch_terminal_media(primary, &lease, notes).await;
    if let Err(error) = &result
        && !matches!(error, Error::LeaseLost)
    {
        admission
            .fail_job(&lease, error.code(), FailureDisposition::SafeRetry)
            .await?;
    }
    result.map(|()| true)
}

async fn dispatch_terminal_media(
    primary: &Primary,
    lease: &Lease,
    notes: &impl TerminalMediaNotes,
) -> Result<(), Error> {
    let (mut db, _) = primary.begin(Lane::Write).await?;
    let (project, family, cutoff, plan): (String, String, time::OffsetDateTime, Value) = sqlx::query_as(
        "SELECT project_id::text,family,created_at,details::jsonb FROM checklist.internal_receipts
         WHERE id=$1 AND family IN ('media_terminal_trigger','media_terminal_warning_page')",
    )
    .bind(&lease.target_id)
    .fetch_one(&mut *db)
    .await?;
    lock_project_work(&mut db, &project).await?;
    let job = lock_lease(&mut db, primary.identity(), lease).await?;
    if job.project_id.as_deref() != Some(&project) || job.target_id != lease.target_id {
        return Err(Error::Conflict);
    }
    let (events, wake) = if family == "media_terminal_trigger" {
        trigger::apply_terminal_trigger(&mut db, lease, notes, &project, cutoff, plan).await?
    } else {
        (
            page::apply_warning_page(&mut db, lease, notes, &project, plan).await?,
            true,
        )
    };
    finish_transaction(db, events, wake).await
}
