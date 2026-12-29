use super::{Lease, LockedJob};
use crate::base::{Error, Identity};
use sqlx::PgConnection;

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
