use super::*;
use checklist_object_recovery::cleanup::{Error as CleanupError, WorkerPermit};

impl BackupWorker {
    pub(super) async fn drain_retiring(&mut self, store: &Store) -> Result<bool, Error> {
        if !self
            .captures
            .has_retiring_incremental()
            .await
            .unwrap_or(false)
        {
            return Ok(false);
        }
        self.automatic_retention(store).await
    }

    pub(super) async fn manual_prune(
        &self,
        operation: &mut PrivateOperation<'_>,
        selection: Selection,
        reviewed: Option<checklist_domain::identity::Digest>,
    ) -> Result<(), Error> {
        let id = operation.id();
        let result = operation
            .stage(async |db| prune_refusal(stage_prune_batch(db, id, selection, reviewed).await))
            .await?;
        if let Some(code) = result {
            let terminal = Terminal::Failure {
                code: code.into(),
                body: None,
            };
            return finish_inline_terminal(operation, terminal).await;
        }
        match operation
            .stage(async |db| next_prune_member(db, id).await)
            .await?
        {
            Ok(value) => {
                finish_inline_terminal(operation, Terminal::Success(ReceiptBody::Inline(value)))
                    .await
            }
            Err(member) => self.retire_manual_member(operation, id, member).await,
        }
    }

    async fn retire_manual_member(
        &self,
        operation: &mut PrivateOperation<'_>,
        id: Uuid,
        member: Retirement,
    ) -> Result<(), Error> {
        let (generation, proof) = self
            .retire(member, async || operation.renew().await)
            .await?;
        operation
            .stage(async move |db| finish_and_complete_prune(db, id, generation, proof).await)
            .await?;
        operation.yield_work().await
    }

    pub(super) async fn automatic_retention(&self, store: &Store) -> Result<bool, Error> {
        let lane = WorkerLane {
            kind: RETENTION_JOB_KIND,
            machine_id: None,
            owner: self.owner,
        };
        let Some(mut lease) = store.claim_jobs(&lane, 1).await?.into_iter().next() else {
            return Ok(false);
        };
        self.step_automatic_retention(store, &mut lease).await
    }

    async fn step_automatic_retention(
        &self,
        store: &Store,
        lease: &mut checklist_store_runtime::queues::Lease,
    ) -> Result<bool, Error> {
        let trigger = Uuid::parse_str(&lease.target_id).map_err(|_| Error::Conflict)?;
        let key = lease.id();
        let status = store
            .backup_retention_step(lease, async |db| {
                prune_refusal(stage_prune_batch(db, key, Selection::Automatic(trigger), None).await)
            })
            .await?;
        if status.is_some() {
            store.defer_job(lease).await?;
            return Ok(false);
        }
        match store
            .backup_retention_step(lease, async |db| next_prune_member(db, key).await)
            .await?
        {
            Ok(value) => store.finish_backup_retention(lease, value).await?,
            Err(member) => {
                self.retire_automatic_member(store, lease, key, member)
                    .await?
            }
        }
        Ok(true)
    }

    async fn retire_automatic_member(
        &self,
        store: &Store,
        lease: &mut checklist_store_runtime::queues::Lease,
        key: Uuid,
        member: Retirement,
    ) -> Result<(), Error> {
        let (generation, proof) = self
            .retire(member, async || store.renew_job(lease).await)
            .await?;
        store
            .backup_retention_step(lease, async move |db| {
                finish_and_complete_prune(db, key, generation, proof).await
            })
            .await?;
        store.defer_job(lease).await
    }

    async fn retire(
        &self,
        member: Retirement,
        renew: impl AsyncFnMut() -> Result<(), Error>,
    ) -> Result<(Uuid, VerifiedRetirement), Error> {
        let generation =
            Uuid::parse_str(&member.backup_id).map_err(|_| Error::RetentionUnproved)?;
        let effect = self.captures.retire(generation, &member.intent);
        renew_during(effect, renew)
            .await?
            .map(|proof| (generation, proof))
            .map_err(|_| Error::EffectRequiresReconciliation)
    }

    pub(super) async fn cleanup_turn(&self, store: &Store, kind: &str) -> Result<bool, Error> {
        let lane = WorkerLane {
            kind,
            machine_id: None,
            owner: self.owner,
        };
        let jobs = store.claim_jobs(&lane, 1).await?;
        let Some(mut lease) = jobs.into_iter().next() else {
            return Ok(false);
        };
        for _ in 0..4 {
            match self.drive_cleanup_turn(store, kind, &mut lease).await? {
                CleanupTurn::Continue => (),
                CleanupTurn::Defer => break,
                CleanupTurn::Done(done) => return Ok(done),
            }
        }
        store.defer_job(&lease).await?;
        Ok(true)
    }

    async fn drive_cleanup_turn(
        &self,
        store: &Store,
        kind: &str,
        lease: &mut checklist_store_runtime::queues::Lease,
    ) -> Result<CleanupTurn, Error> {
        store.renew_job(lease).await?;
        let permit = WorkerPermit {
            job_id: lease.id(),
            owner: lease.owner(),
            epoch: lease.epoch(),
        };
        let step = self.cleanup_step(kind, permit);
        match renew_during(step, async || store.renew_job(lease).await).await? {
            Ok(Step::Finished) => {
                store.complete_job(lease).await?;
                Ok(CleanupTurn::Done(true))
            }
            Ok(Step::Recorded | Step::Admitted) => Ok(CleanupTurn::Continue),
            Err(CleanupError::Busy | CleanupError::CaptureBlocked) => Ok(CleanupTurn::Defer),
            Err(error) => {
                store
                    .fail_job(lease, error.code(), FailureDisposition::SafeRetry)
                    .await?;
                Ok(CleanupTurn::Done(false))
            }
        }
    }
    async fn cleanup_step(&self, kind: &str, permit: WorkerPermit) -> Result<Step, CleanupError> {
        if kind == "retention_bytes" {
            self.cleanup
                .step_exact(
                    permit,
                    checklist_store_runtime::production::recheck_retention_object,
                )
                .await
        } else {
            self.cleanup.step(permit).await
        }
    }
}

enum CleanupTurn {
    Continue,
    Defer,
    Done(bool),
}

async fn finish_inline_terminal(
    operation: &mut PrivateOperation<'_>,
    terminal: Terminal,
) -> Result<(), Error> {
    operation
        .finish(async move |_| Ok(TransactionWork::new(terminal)))
        .await
}

async fn finish_and_complete_prune(
    db: &mut sqlx::PgConnection,
    batch_id: Uuid,
    generation: Uuid,
    proof: checklist_object_recovery::backups::VerifiedRetirement,
) -> Result<(), Error> {
    finish_prune(db, proof).await?;
    complete_prune_member(db, batch_id, generation).await
}

fn prune_refusal(result: Result<(), PruneError>) -> Result<Option<&'static str>, Error> {
    match result {
        Ok(()) => Ok(None),
        Err(PruneError::Store(error)) => Err(error),
        Err(error) => Ok(Some(error.code())),
    }
}
