use checklist_store_admission::queues::Lease;
use checklist_store_admission::{
    AdmissionStore, Authorize, Caller, OperationRun, Scope, Terminal, TransactionWork,
};
use checklist_store_backup_records::{
    attention::record_generation_failure, lock as lock_backups, restore::reconcile_restore_holds,
    retention_completed_event,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_operations::{maintenance::private_binding, routing::PRIVATE_METHODS};
use sqlx::PgConnection;
use uuid::Uuid;

pub struct PrivateOperation<'a, P> {
    primary: &'a Primary,
    admission: &'a AdmissionStore,
    lease: Lease,
    policy: P,
    project: Option<String>,
    grant: Option<i64>,
    id: Uuid,
    run: OperationRun,
}

pub async fn claim_private_operation<'a, P: PrivatePolicy>(
    primary: &'a Primary,
    admission: &'a AdmissionStore,
    owner: Uuid,
    construct_policy: impl FnOnce(
        &checklist_store_operations::maintenance::PrivateBinding,
    ) -> Result<P, Error>
    + Send,
) -> Result<Option<PrivateOperation<'a, P>>, Error> {
    let jobs = admission
        .claim_operation_jobs(owner, PRIVATE_METHODS, 1)
        .await?;
    let Some(lease) = jobs.into_iter().next() else {
        return Ok(None);
    };
    let id = Uuid::parse_str(&lease.target_id).map_err(|_| Error::Conflict)?;
    let (mut tx, _) = primary.begin(Lane::Read).await?;
    let binding = private_binding(&mut tx, id).await?;
    tx.commit().await?;
    let policy = construct_policy(&binding)?;
    let method = policy.method();
    let scope = scope(binding.project.as_deref(), binding.grant)?;
    let run = match admission
        .start_resumable_operation(policy.caller(), scope, id, &lease, &policy)
        .await
    {
        Err(Error::EffectRequiresReconciliation) if is_restore(method) => {
            reconcile_private_restore_holds(primary).await?;
            return Ok(None);
        }
        result => result?,
    };
    Ok(Some(PrivateOperation {
        primary,
        admission,
        lease,
        policy,
        project: binding.project,
        grant: binding.grant,
        id,
        run,
    }))
}

impl<P: PrivatePolicy> PrivateOperation<'_, P> {
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn method(&self) -> &'static str {
        self.policy.method()
    }

    pub fn intent(&self) -> &checklist_store_admission::ReceiptBody {
        &self.run.intent
    }

    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    pub async fn renew(&mut self) -> Result<(), Error> {
        self.admission.renew_job(&mut self.lease).await
    }

    pub async fn yield_work(&self) -> Result<(), Error> {
        self.admission.defer_job(&self.lease).await
    }

    pub fn run(&self) -> &OperationRun {
        &self.run
    }
    pub fn lease(&self) -> &Lease {
        &self.lease
    }
    pub async fn finish_restore_hold(&self) -> Result<(), Error> {
        let (mut tx, _) = self.primary.begin(Lane::Write).await?;
        checklist_store_backup_records::restore::release_restore_hold(&mut tx, self.id).await?;
        tx.commit().await?;
        Ok(())
    }
    pub async fn stage<T>(
        &self,
        apply: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.admission
            .stage_running_operation(
                (
                    self.policy.caller(),
                    scope(self.project.as_deref(), self.grant)?,
                ),
                &self.run,
                &self.lease,
                &self.policy,
                apply,
            )
            .await
    }

    pub async fn finish<F>(&self, apply: F) -> Result<(), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<TransactionWork<Terminal>, Error>,
    {
        self.admission
            .finish_operation(
                (
                    self.policy.caller(),
                    scope(self.project.as_deref(), self.grant)?,
                ),
                &self.run,
                &self.lease,
                &self.policy,
                apply,
            )
            .await
    }
}

/// Run only in the private lane, when no earlier restore writer can still
/// use these sources. An interrupted target remains isolated from ingress.
pub async fn reconcile_private_restore_holds(primary: &Primary) -> Result<(), Error> {
    let (mut tx, _) = primary.begin(Lane::Write).await?;
    reconcile_restore_holds(&mut tx).await?;
    tx.commit().await?;
    Ok(())
}

pub async fn next_exhausted_backup_create(
    admission: &AdmissionStore,
) -> Result<Option<Uuid>, Error> {
    admission.next_exhausted_operation("backup_create").await
}

/// Return one `backup_create` operation in this incarnation whose operation row
/// is already terminally `failed` with no ready or leased worker job, yet whose
/// capture barrier is still open in `draining` or `capturing`.
pub async fn next_abandoned_backup_capture(primary: &Primary) -> Result<Option<Uuid>, Error> {
    let (mut tx, _) = primary.begin(Lane::Read).await?;
    let id: Option<Uuid> = sqlx::query_scalar(
        "SELECT o.id
         FROM checklist.backup_capture_barriers b
         JOIN checklist.operations o
           ON o.id = CASE
               WHEN pg_input_is_valid(b.backup_id, 'uuid')
                AND b.backup_id ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
               THEN b.backup_id::uuid
           END
         WHERE b.state IN ('draining', 'capturing')
           AND o.incarnation = $1
           AND o.method = 'backup_create'
           AND o.state = 'failed'
           AND NOT EXISTS (
               SELECT 1 FROM checklist.worker_jobs j
               WHERE j.kind = 'operation' AND j.target_id = b.backup_id
                 AND j.dedupe_key = b.backup_id AND j.state IN ('ready', 'leased')
           )
         ORDER BY b.backup_id
         LIMIT 1",
    )
    .bind(primary.identity().incarnation)
    .fetch_optional(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(id)
}

pub async fn finish_exhausted_backup_create(
    admission: &AdmissionStore,
    operation: Uuid,
) -> Result<bool, Error> {
    admission
        .finish_exhausted_operation(operation, "backup_create", async move |db| {
            lock_backups(db).await?;
            let active: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.backup_capture_barriers
                               WHERE backup_id = $1 AND state IN ('draining', 'capturing'))",
            )
            .bind(operation.to_string())
            .fetch_one(&mut *db)
            .await?;
            if active {
                return Err(Error::EffectRequiresReconciliation);
            }
            let event =
                record_generation_failure(db, operation, "WORKER_ATTEMPTS_EXHAUSTED", None).await?;
            Ok(event.into_iter().collect())
        })
        .await
}

pub async fn terminal_backup_create_ids(
    primary: &Primary,
    ids: &[Uuid],
) -> Result<Vec<Uuid>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let (mut tx, _) = primary.begin(Lane::Read).await?;
    let rows: Vec<Uuid> = sqlx::query_scalar(
        "SELECT o.id
         FROM checklist.operations o
         WHERE o.id = ANY($1)
           AND o.method = 'backup_create'
           AND o.state IN ('succeeded', 'failed')
           AND NOT EXISTS (
               SELECT 1 FROM checklist.backup_capture_barriers b
               WHERE b.backup_id = o.id::text AND b.state IN ('draining', 'capturing')
           )",
    )
    .bind(ids)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(rows)
}

pub async fn backup_retention_step<T>(
    primary: &Primary,
    lease: &Lease,
    apply: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
) -> Result<T, Error> {
    let (mut db, _) = primary.begin(Lane::Write).await?;
    let job =
        checklist_store_admission::queues::lock_lease(&mut db, primary.identity(), lease).await?;
    if job.kind != checklist_store_backup_records::RETENTION_JOB_KIND || job.project_id.is_some() {
        return Err(Error::LeaseLost);
    }
    let result = apply(&mut db).await?;
    checklist_store_admission::queues::require_live_lease(&mut db, lease).await?;
    db.commit().await?;
    Ok(result)
}

pub async fn finish_backup_retention(
    primary: &Primary,
    lease: &Lease,
    data: serde_json::Value,
) -> Result<(), Error> {
    let (mut db, _) = primary.begin(Lane::Write).await?;
    let job =
        checklist_store_admission::queues::lock_lease(&mut db, primary.identity(), lease).await?;
    if job.kind != checklist_store_backup_records::RETENTION_JOB_KIND || job.project_id.is_some() {
        return Err(Error::LeaseLost);
    }
    let event = retention_completed_event(data, job.target_id);
    checklist_store_admission::queues::finish_lease(&mut db, lease).await?;
    checklist_store_events::finish_transaction(db, vec![event], false).await
}

fn is_restore(method: &str) -> bool {
    matches!(method, "restore_preview" | "restore_create")
}

fn scope(project: Option<&str>, grant: Option<i64>) -> Result<Scope<'_>, Error> {
    match (project, grant) {
        (Some(id), Some(grant_generation)) => Ok(Scope::Project {
            id,
            grant_generation,
        }),
        (None, None) => Ok(Scope::Installation),
        _ => Err(Error::Conflict),
    }
}

pub trait PrivatePolicy: Authorize {
    fn caller(&self) -> Caller<'_>;
    fn method(&self) -> &'static str;
}
