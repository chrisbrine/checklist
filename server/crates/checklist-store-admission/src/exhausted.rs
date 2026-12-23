use crate::AdmissionStore;
use crate::base::{Error, Lane};
use crate::commands::{CommandRow, command_row, lock_publication};
use crate::events::finish_transaction;
use crate::operations::{OperationRow, retire_publication, row_by_command, save_failure};
use crate::{ReceiptBody, RemovalScope, repair_semantic_commits};
use checklist_store_events::EventDraft;
use serde_json::json;
use sqlx::PgConnection;
use uuid::Uuid;

const EXHAUSTED_CODE: &str = "WORKER_ATTEMPTS_EXHAUSTED";

/// Settle at most this many operations in one turn. The next turn goes on.
const SETTLE: usize = 16;

struct LockedOpen {
    command: CommandRow,
    row: OperationRow,
    removal_epoch: i64,
}

impl AdmissionStore {
    /// Return one active operation in this incarnation whose worker job is
    /// already suspended with exhausted attempts and no live lease.
    pub async fn next_exhausted_operation(&self, method: &str) -> Result<Option<Uuid>, Error> {
        let (mut tx, _) = self.begin(Lane::Read).await?;
        let id: Option<Uuid> = sqlx::query_scalar(include_str!("operations/next_exhausted.sql"))
            .bind(self.identity.incarnation)
            .bind(method)
            .bind(EXHAUSTED_CODE)
            .fetch_optional(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Reconcile an exhausted private operation atomically after its external
    /// effect has been aborted (or proven semantically committed).
    pub async fn finish_exhausted_operation<F>(
        &self,
        id: Uuid,
        method: &str,
        apply: F,
    ) -> Result<bool, Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<Vec<EventDraft>, Error>,
    {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let locked = self.lock_open(&mut tx, id, method).await?;
        let job = lock_exhausted_job(&mut tx, id).await?;
        let Some((locked, job)) = locked.zip(job) else {
            tx.commit().await?;
            return Ok(false);
        };
        commit_exhausted_outcome(tx, locked, job, id, apply).await?;
        Ok(true)
    }

    /// End the active operations of `method` whose worker job has failed for good, each with the
    /// code of its job. Nothing else would end them: no worker claims a failed job again.
    pub async fn settle_failed_operations(&self, method: &str) -> Result<usize, Error> {
        let mut settled = 0;
        while settled < SETTLE && self.settle_next(method).await? {
            settled += 1;
        }
        Ok(settled)
    }

    async fn settle_next(&self, method: &str) -> Result<bool, Error> {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let next: Option<(Uuid, String, Option<Uuid>)> =
            sqlx::query_as(include_str!("operations/next_failed.sql"))
                .bind(self.identity.incarnation)
                .bind(method)
                .bind(EXHAUSTED_CODE)
                .fetch_optional(&mut *tx)
                .await?;
        let Some((id, code, suspended)) = next else {
            tx.commit().await?;
            return Ok(false);
        };
        // Another worker that settled it first leaves nothing to lock.
        if let Some(locked) = self.lock_open(&mut tx, id, method).await? {
            end_failed(&mut tx, &locked, id, &code, suspended).await?;
        }
        finish_transaction(tx, Vec::new(), true).await?;
        Ok(true)
    }

    async fn lock_open(
        &self,
        db: &mut PgConnection,
        id: Uuid,
        method: &str,
    ) -> Result<Option<LockedOpen>, Error> {
        let Some((principal, command_id, project_id, removal_scope)) =
            self.address(db, id, method).await?
        else {
            return Ok(None);
        };
        let removal = parse_removal_scope(&removal_scope)?;
        let removal_epoch =
            lock_publication(&mut *db, removal, project_id.as_deref(), false).await?;
        let Some(command) = command_row(&mut *db, &principal, &command_id).await? else {
            return Ok(None);
        };
        let Some(row) = row_by_command(&mut *db, &principal, &command_id).await? else {
            return Ok(None);
        };
        if !matches!(row.state.as_str(), "queued" | "running")
            || row.incarnation != self.identity.incarnation
        {
            return Ok(None);
        }
        Ok(Some(LockedOpen {
            command,
            row,
            removal_epoch,
        }))
    }

    async fn address(
        &self,
        db: &mut PgConnection,
        id: Uuid,
        method: &str,
    ) -> Result<Option<(String, String, Option<String>, String)>, Error> {
        Ok(sqlx::query_as(
            "SELECT principal::text, command_id::text, project_id::text, removal_scope
             FROM checklist.operations
             WHERE id = $1 AND method = $2 AND incarnation = $3",
        )
        .bind(id)
        .bind(method)
        .bind(self.identity.incarnation)
        .fetch_optional(db)
        .await?)
    }
}

fn parse_removal_scope(value: &str) -> Result<RemovalScope, Error> {
    match value {
        "store" => Ok(RemovalScope::Store),
        "project" => Ok(RemovalScope::Project),
        _ => Err(Error::Conflict),
    }
}

async fn lock_exhausted_job(db: &mut PgConnection, id: Uuid) -> Result<Option<Uuid>, Error> {
    let target = id.to_string();
    Ok(sqlx::query_scalar(
        "SELECT id FROM checklist.worker_jobs
         WHERE kind = 'operation' AND target_id = $1 AND dedupe_key = $1
           AND state = 'suspended' AND last_error_code = $2
           AND lease_owner IS NULL AND lease_until IS NULL
         FOR UPDATE",
    )
    .bind(&target)
    .bind(EXHAUSTED_CODE)
    .fetch_optional(db)
    .await?)
}

async fn end_failed(
    db: &mut PgConnection,
    locked: &LockedOpen,
    id: Uuid,
    code: &str,
    suspended: Option<Uuid>,
) -> Result<(), Error> {
    if repair_semantic_commits(db, Some(id)).await? > 0 {
        return Ok(());
    }
    record_terminal(db, locked, id, code).await?;
    match suspended {
        Some(job) => set_exhausted_job_failed(db, job).await,
        None => Ok(()),
    }
}

async fn record_terminal(
    db: &mut PgConnection,
    locked: &LockedOpen,
    id: Uuid,
    code: &str,
) -> Result<(), Error> {
    if locked.command.expired || locked.row.captured_removal_epoch != Some(locked.removal_epoch) {
        retire_publication(db, &locked.command, id).await
    } else {
        let body = ReceiptBody::Inline(json!({"failure_id": id}));
        save_failure(db, &locked.command, &locked.row, code, Some(&body)).await
    }
}

async fn commit_exhausted_outcome<F>(
    mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
    locked: LockedOpen,
    job: Uuid,
    id: Uuid,
    apply: F,
) -> Result<(), Error>
where
    F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<Vec<EventDraft>, Error>,
{
    if repair_semantic_commits(&mut tx, Some(id)).await? > 0 {
        tx.commit().await?;
        return Ok(());
    }
    let events = apply(&mut tx).await?;
    record_terminal(&mut tx, &locked, id, EXHAUSTED_CODE).await?;
    set_exhausted_job_failed(&mut tx, job).await?;
    finish_transaction(tx, events, true).await
}

async fn set_exhausted_job_failed(db: &mut PgConnection, job_id: Uuid) -> Result<(), Error> {
    let changed = sqlx::query(
        "UPDATE checklist.worker_jobs
         SET state = 'failed', lease_epoch = lease_epoch + 1
         WHERE id = $1 AND state = 'suspended'",
    )
    .bind(job_id)
    .execute(db)
    .await?
    .rows_affected();
    if changed != 1 {
        return Err(Error::LeaseLost);
    }
    Ok(())
}
