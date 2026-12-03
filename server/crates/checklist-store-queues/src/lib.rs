//! Durable job enqueueing on a caller's existing transaction.

use checklist_store_core::Error;
use sqlx::PgConnection;
use uuid::Uuid;

pub struct Job<'a> {
    pub kind: &'a str,
    pub dedupe_key: &'a str,
    pub project_id: Option<&'a str>,
    pub machine_id: Option<&'a str>,
    pub target_id: &'a str,
    pub target_generation: Option<i64>,
}

/// Enqueue only inside a store-controlled domain transaction. The caller
/// sets TransactionWork::wake_jobs so any waiters wake after the commit.
pub async fn enqueue_job(db: &mut PgConnection, job: &Job<'_>) -> Result<Uuid, Error> {
    let id = Uuid::new_v4();
    insert_job(db, job, id).await?;
    sqlx::query_scalar!(
        "SELECT id FROM checklist.worker_jobs WHERE kind = $1 AND dedupe_key = $2
           AND project_id IS NOT DISTINCT FROM $3 AND machine_id IS NOT DISTINCT FROM $4
           AND target_id = $5 AND expected_target_generation IS NOT DISTINCT FROM $6",
        job.kind,
        job.dedupe_key,
        job.project_id,
        job.machine_id,
        job.target_id,
        job.target_generation
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Conflict)
}

async fn insert_job(db: &mut PgConnection, job: &Job<'_>, id: Uuid) -> Result<(), Error> {
    sqlx::query!(
        "INSERT INTO checklist.worker_jobs
           (id,kind,dedupe_key,project_id,machine_id,target_id,state,available_at,expected_target_generation)
         VALUES ($1,$2,$3,$4,$5,$6,'ready',clock_timestamp(),$7)
         ON CONFLICT (kind,dedupe_key) DO NOTHING",
        id,
        job.kind,
        job.dedupe_key,
        job.project_id,
        job.machine_id,
        job.target_id,
        job.target_generation
    )
    .execute(db)
    .await?;
    Ok(())
}

pub async fn queue_operation(
    db: &mut PgConnection,
    operation: Uuid,
    project_id: Option<&str>,
) -> Result<(), Error> {
    let target = operation.to_string();
    let id = enqueue_job(
        db,
        &Job {
            kind: "operation",
            dedupe_key: &target,
            project_id,
            machine_id: None,
            target_id: &target,
            target_generation: None,
        },
    )
    .await?;
    sqlx::query!(
        "UPDATE checklist.worker_jobs SET state = 'ready', available_at = clock_timestamp(),
             lease_owner = NULL, lease_until = NULL, attempt_count = 0, last_error_code = NULL
         WHERE id = $1 AND state IN ('complete','failed','suspended')",
        id
    )
    .execute(db)
    .await?;
    Ok(())
}
