//! Durable worker leases and admission of external effects.

#[cfg(feature = "difftest-fixture")]
mod delivery;

#[cfg(feature = "difftest-fixture")]
pub use delivery::{DeliveryDisposition, DeliveryPermit};

use crate::AdmissionStore;
use crate::base::{Error, Identity, Lane};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

const LEASE_LIMIT: u8 = 16;
pub(crate) const MAX_ATTEMPTS: i32 = 4;

pub use checklist_store_queues::queue_operation;
pub use checklist_store_queues::{Job, enqueue_job};

pub struct WorkerLane<'a> {
    pub kind: &'a str,
    pub machine_id: Option<&'a str>,
    pub owner: Uuid,
}

#[derive(Clone, Debug)]
pub struct Lease {
    pub(crate) identity: Identity,
    pub(crate) id: Uuid,
    pub(crate) owner: Uuid,
    pub(crate) epoch: i64,
    pub target_id: String,
    pub deadline: OffsetDateTime,
}

impl Lease {
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn epoch(&self) -> i64 {
        self.epoch
    }

    pub fn worker_permit(&self) -> checklist_object_recovery::cleanup::WorkerPermit {
        checklist_object_recovery::cleanup::WorkerPermit {
            job_id: self.id,
            owner: self.owner,
            epoch: self.epoch,
        }
    }
}

pub struct LockedJob {
    pub kind: String,
    pub dedupe_key: String,
    pub project_id: Option<String>,
    pub machine_id: Option<String>,
    pub target_id: String,
    #[cfg(feature = "difftest-fixture")]
    pub expected_target_generation: Option<i64>,
    attempt_count: i32,
}

#[derive(Clone, Copy)]
pub enum FailureDisposition {
    Terminal,
    SafeRetry,
    ReconcileEffect,
}

impl AdmissionStore {
    /// Claim at most 16 jobs. Expired or uncertain external work still needs
    /// exact effect reconciliation before another send can be admitted.
    pub async fn claim_jobs(&self, lane: &WorkerLane<'_>, limit: u8) -> Result<Vec<Lease>, Error> {
        self.claim_selected_jobs(lane, limit, None, None).await
    }

    pub async fn claim_operation_jobs(
        &self,
        owner: Uuid,
        methods: &[&str],
        limit: u8,
    ) -> Result<Vec<Lease>, Error> {
        self.claim_selected_jobs(
            &WorkerLane {
                kind: "operation",
                machine_id: None,
                owner,
            },
            limit,
            Some(methods),
            None,
        )
        .await
    }

    pub async fn claim_exact_operation_job(
        &self,
        operation: Uuid,
        method: &'static str,
    ) -> Result<Option<Lease>, Error> {
        let lane = WorkerLane {
            kind: "operation",
            machine_id: None,
            owner: Uuid::new_v4(),
        };
        Ok(self
            .claim_selected_jobs(&lane, 1, Some(&[method]), Some(operation))
            .await?
            .into_iter()
            .next())
    }

    async fn claim_selected_jobs(
        &self,
        lane: &WorkerLane<'_>,
        limit: u8,
        methods: Option<&[&str]>,
        target: Option<Uuid>,
    ) -> Result<Vec<Lease>, Error> {
        if !(1..=LEASE_LIMIT).contains(&limit) {
            return Err(Error::InvalidInput);
        }
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let rows: Vec<JobLease> = sqlx::query_as(
            "WITH due AS (
                 SELECT id FROM checklist.worker_jobs
                 WHERE kind = $1 AND machine_id IS NOT DISTINCT FROM $2
                   AND ($7::uuid IS NULL OR target_id=$7::uuid::text)
                   AND ($6::text[] IS NULL OR EXISTS (
                     SELECT FROM checklist.operations o
                     WHERE o.id::text=worker_jobs.target_id AND o.method=ANY($6)
                       AND (o.method<>'media_round_delete' OR NOT EXISTS (
                          SELECT FROM checklist.operations h WHERE h.project_id=o.project_id
                            AND h.method='media_round_delete' AND h.state IN ('queued','running')
                            AND (h.created_at,h.id)<(o.created_at,o.id)
                       ))
                   ))
                   AND (state = 'ready' AND available_at <= statement_timestamp()
                     OR state = 'leased' AND lease_until <= statement_timestamp())
                 ORDER BY CASE WHEN state = 'leased' THEN lease_until ELSE available_at END, id
                 LIMIT $3 FOR UPDATE SKIP LOCKED
               )
               UPDATE checklist.worker_jobs j
               SET state = CASE WHEN attempt_count >= $5 THEN 'suspended' ELSE 'leased' END,
                   last_error_code = CASE WHEN attempt_count >= $5 THEN 'WORKER_ATTEMPTS_EXHAUSTED'
                                          ELSE last_error_code END,
                   lease_owner = CASE WHEN attempt_count >= $5 THEN NULL ELSE $4::uuid END,
                   lease_until = CASE WHEN attempt_count >= $5 THEN NULL
                                      ELSE clock_timestamp() + interval '30 seconds' END,
                   lease_epoch = lease_epoch + 1, attempt_count = LEAST(attempt_count + 1, $5)
               FROM due WHERE j.id = due.id
               RETURNING j.id, lease_epoch, lease_until,target_id::text",
        )
        .bind(lane.kind)
        .bind(lane.machine_id)
        .bind(i64::from(limit))
        .bind(lane.owner)
        .bind(MAX_ATTEMPTS)
        .bind(methods)
        .bind(target)
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .filter_map(|row| {
                Some(Lease {
                    identity: self.identity,
                    id: row.id,
                    owner: lane.owner,
                    epoch: row.lease_epoch,
                    deadline: row.lease_until?,
                    target_id: row.target_id,
                })
            })
            .collect())
    }

    pub async fn renew_job(&self, lease: &mut Lease) -> Result<(), Error> {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        lock_lease(&mut tx, self.identity, lease).await?;
        let deadline = sqlx::query_scalar!(
            r#"UPDATE checklist.worker_jobs SET lease_until = clock_timestamp() + interval '30 seconds'
               WHERE id = $1 AND state = 'leased' AND lease_owner = $2 AND lease_epoch = $3
                 AND lease_until > clock_timestamp() RETURNING lease_until AS "until!""#,
            lease.id,
            lease.owner,
            lease.epoch
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::LeaseLost)?;
        tx.commit().await?;
        lease.deadline = deadline;
        Ok(())
    }

    pub async fn complete_job(&self, lease: &Lease) -> Result<(), Error> {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let job = lock_lease(&mut tx, self.identity, lease).await?;
        if job.kind == "operation" || job.kind == "delivery" {
            return Err(Error::Conflict);
        }
        finish_lease(&mut tx, lease).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Yield a bounded worker pass while retaining the original durable job.
    pub async fn defer_job(&self, lease: &Lease) -> Result<(), Error> {
        let (mut db, _) = self.begin(Lane::Write).await?;
        lock_lease(&mut db, self.identity, lease).await?;
        sqlx::query(
            "UPDATE checklist.worker_jobs SET state='ready',lease_owner=NULL,lease_until=NULL,
                available_at=clock_timestamp()+interval '2 seconds',
                attempt_count=GREATEST(attempt_count-1,0) WHERE id=$1 AND lease_epoch=$2",
        )
        .bind(lease.id)
        .bind(lease.epoch)
        .execute(&mut *db)
        .await?;
        db.commit().await?;
        Ok(())
    }

    /// Set the worker outcome under the exact lease. The family must prove
    /// effect absence or provider idempotency before choosing SafeRetry.
    pub async fn fail_job(
        &self,
        lease: &Lease,
        code: &str,
        disposition: FailureDisposition,
    ) -> Result<(), Error> {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let job = lock_lease(&mut tx, self.identity, lease).await?;
        let retry_seconds = match (disposition, job.attempt_count) {
            (FailureDisposition::SafeRetry, 1) => Some(1),
            (FailureDisposition::SafeRetry, 2) => Some(5),
            (FailureDisposition::SafeRetry, 3) => Some(30),
            _ => None,
        };
        let state = match (disposition, retry_seconds) {
            (FailureDisposition::ReconcileEffect, _) => "suspended",
            (_, Some(_)) => "ready",
            _ => "failed",
        };
        let updated = sqlx::query!(
            "UPDATE checklist.worker_jobs SET state = $4, last_error_code = $5,
                 lease_owner = NULL, lease_until = NULL,
                 available_at = COALESCE(clock_timestamp() + $6 * interval '1 second', available_at)
             WHERE id = $1 AND state = 'leased' AND lease_owner = $2 AND lease_epoch = $3
               AND lease_until > clock_timestamp()",
            lease.id,
            lease.owner,
            lease.epoch,
            state,
            code,
            retry_seconds.map(f64::from)
        )
        .execute(&mut *tx)
        .await?;
        if updated.rows_affected() != 1 {
            return Err(Error::LeaseLost);
        }
        crate::events::finish_transaction(tx, Vec::new(), retry_seconds.is_some()).await
    }
}

pub async fn lock_lease(
    db: &mut PgConnection,
    identity: Identity,
    lease: &Lease,
) -> Result<LockedJob, Error> {
    if lease.identity != identity {
        return Err(Error::LeaseLost);
    }
    // The materialized row is locked before PostgreSQL evaluates its deadline.
    let locked = sqlx::query!(
        r#"WITH locked AS MATERIALIZED (
               SELECT kind, dedupe_key, project_id, machine_id, target_id,
                      expected_target_generation, attempt_count, lease_until
               FROM checklist.worker_jobs
               WHERE id = $1 AND state = 'leased' AND lease_owner = $2 AND lease_epoch = $3
               FOR UPDATE
           )
           SELECT kind AS "kind!", dedupe_key::text AS "dedupe_key!", project_id::text AS "project_id?", machine_id::text AS "machine_id?",
                  target_id::text AS "target_id!", expected_target_generation::bigint AS "expected_target_generation?",
                  attempt_count AS "attempt_count!"
           FROM locked WHERE lease_until > clock_timestamp()"#,
        lease.id,
        lease.owner,
        lease.epoch
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::LeaseLost)?;
    Ok(LockedJob {
        kind: locked.kind,
        dedupe_key: locked.dedupe_key,
        project_id: locked.project_id,
        machine_id: locked.machine_id,
        target_id: locked.target_id,
        #[cfg(feature = "difftest-fixture")]
        expected_target_generation: locked.expected_target_generation,
        attempt_count: locked.attempt_count,
    })
}

/// Recheck the exact lease immediately before committing a permit, while still holding its row lock.
pub async fn require_live_lease(db: &mut PgConnection, lease: &Lease) -> Result<(), Error> {
    sqlx::query_scalar!(
        "SELECT 1 FROM checklist.worker_jobs
         WHERE id = $1 AND state = 'leased' AND lease_owner = $2 AND lease_epoch = $3
           AND lease_until > clock_timestamp()",
        lease.id,
        lease.owner,
        lease.epoch
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::LeaseLost)?;
    Ok(())
}

pub async fn finish_lease(db: &mut PgConnection, lease: &Lease) -> Result<(), Error> {
    let updated = sqlx::query!(
        "UPDATE checklist.worker_jobs SET state = 'complete', lease_owner = NULL, lease_until = NULL
         WHERE id = $1 AND state = 'leased' AND lease_owner = $2 AND lease_epoch = $3
           AND lease_until > clock_timestamp()",
        lease.id,
        lease.owner,
        lease.epoch
    )
    .execute(db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::LeaseLost);
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct JobLease {
    id: Uuid,
    lease_epoch: i64,
    lease_until: Option<OffsetDateTime>,
    target_id: String,
}
