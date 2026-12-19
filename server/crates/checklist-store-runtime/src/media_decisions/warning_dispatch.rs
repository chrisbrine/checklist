mod page;
mod trigger;

use super::{Fault, TerminalMediaNotes};
use crate::{
    Error, Store,
    base::Lane,
    communication::TerminalNotes,
    events::finish_transaction,
    queues::{FailureDisposition, Lease, WorkerLane, finish_lease, lock_lease},
};
use checklist_store_media_decisions::{
    TERMINAL_JOB_KIND as JOB_KIND, TERMINAL_PAGE_SIZE as PAGE_SIZE, Trigger,
};
use serde_json::{Value, json};
use uuid::Uuid;

fn media_error(error: Fault) -> Error {
    match error {
        Fault::Auth(error) => error.into(),
        Fault::Rule(..) => Error::Conflict,
    }
}

impl Store {
    /// Dispatch one terminal media trigger or warning page; true when claimed.
    pub async fn terminal_media_turn(&self, owner: Uuid) -> Result<bool, Error> {
        self.terminal_media_turn_with(owner, &TerminalNotes).await
    }

    pub async fn terminal_media_turn_with(
        &self,
        owner: Uuid,
        notes: &impl TerminalMediaNotes,
    ) -> Result<bool, Error> {
        let lane = WorkerLane {
            kind: JOB_KIND,
            machine_id: None,
            owner,
        };
        let Some(lease) = self.claim_jobs(&lane, 1).await?.into_iter().next() else {
            return Ok(false);
        };
        let result = self.dispatch_terminal_media(&lease, notes).await;
        if let Err(error) = &result
            && !matches!(error, Error::LeaseLost)
        {
            self.fail_job(&lease, error.code(), FailureDisposition::SafeRetry)
                .await?;
        }
        result.map(|()| true)
    }

    async fn dispatch_terminal_media(
        &self,
        lease: &Lease,
        notes: &impl TerminalMediaNotes,
    ) -> Result<(), Error> {
        let (mut db, _) = self.begin(Lane::Write).await?;
        let (project, family, cutoff, plan): (String, String, time::OffsetDateTime, Value) = sqlx::query_as(
            "SELECT project_id::text,family,created_at,details::jsonb FROM checklist.internal_receipts
             WHERE id=$1 AND family IN ('media_terminal_trigger','media_terminal_warning_page')",
        )
        .bind(&lease.target_id)
        .fetch_one(&mut *db)
        .await?;
        crate::projects::lock_project_work(&mut db, &project).await?;
        let job = lock_lease(&mut db, self.identity(), lease).await?;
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
}
