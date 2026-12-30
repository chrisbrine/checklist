use std::sync::atomic::{AtomicU64, Ordering};

use sqlx::{PgConnection, PgPool, Postgres, Transaction};

use crate::Error;

// Distinct from domain, record-order and event-clock locks. Consumers of the
// admission fence must use this key for writes that enter through other lanes.
const ADMISSION_LOCK: i64 = 0x434c_4144_4d49_5401;
const _: () = assert!(ADMISSION_LOCK == 4_849_322_660_381_414_401);

const BEGIN_OBSERVATION_SNAPSHOT: &str = "\
BEGIN ISOLATION LEVEL REPEATABLE READ;
SET LOCAL TIME ZONE 'UTC';
SET LOCAL DateStyle = 'ISO, YMD';
SET LOCAL lock_timeout = '1500ms';
SET LOCAL statement_timeout = '5s'";

const BEGIN_SHARED_READ_COMMITTED: &str = "\
BEGIN ISOLATION LEVEL READ COMMITTED;
SET LOCAL TIME ZONE 'UTC';
SET LOCAL DateStyle = 'ISO, YMD';
SET LOCAL lock_timeout = '1500ms';
SET LOCAL statement_timeout = '5s';
SELECT pg_advisory_xact_lock_shared(4849322660381414401)";

// REPEATABLE READ freezes its transaction snapshot on the first SELECT.
// Acquire the shared admission lock before opening the REPEATABLE READ
// transaction, then hand it off to a transaction-scoped lock (instant via
// PostgreSQL's LocalLockTable even with a queued exclusive waiter) so the
// snapshot is guaranteed to observe every exclusive maintenance commit.
macro_rules! shared_snapshot_sql {
    ($acquire_lock_timeout:literal) => {
        concat!(
            "BEGIN ISOLATION LEVEL READ COMMITTED;\n",
            "SET LOCAL lock_timeout = '",
            $acquire_lock_timeout,
            "';\n",
            "SET LOCAL statement_timeout = '5s';\n",
            "SELECT pg_advisory_lock_shared(4849322660381414401);\n",
            "COMMIT;\n",
            "BEGIN ISOLATION LEVEL REPEATABLE READ;\n",
            "SET LOCAL TIME ZONE 'UTC';\n",
            "SET LOCAL DateStyle = 'ISO, YMD';\n",
            "SET LOCAL lock_timeout = '1500ms';\n",
            "SET LOCAL statement_timeout = '5s';\n",
            "SELECT pg_advisory_xact_lock_shared(4849322660381414401),\n",
            "       pg_advisory_unlock_shared(4849322660381414401)"
        )
    };
}

const BEGIN_SHARED_SNAPSHOT: &str = shared_snapshot_sql!("1500ms");

const BEGIN_SHARED_NOW_READ_COMMITTED: &str = "\
BEGIN ISOLATION LEVEL READ COMMITTED;
SET LOCAL TIME ZONE 'UTC';
SET LOCAL DateStyle = 'ISO, YMD';
SET LOCAL lock_timeout = '1ms';
SET LOCAL statement_timeout = '5s';
SELECT pg_advisory_xact_lock_shared(4849322660381414401);
SET LOCAL lock_timeout = '1500ms'";

const BEGIN_SHARED_NOW_SNAPSHOT: &str = shared_snapshot_sql!("1ms");

const BEGIN_EXCLUSIVE: &str = "\
BEGIN ISOLATION LEVEL READ COMMITTED;
SET LOCAL TIME ZONE 'UTC';
SET LOCAL DateStyle = 'ISO, YMD';
SET LOCAL lock_timeout = '1500ms';
SET LOCAL statement_timeout = '5s';
SELECT pg_advisory_xact_lock(4849322660381414401)";

pub(super) async fn active_writer_holds(
    db: &mut PgConnection,
) -> Result<Vec<serde_json::Value>, Error> {
    Ok(sqlx::query_scalar(include_str!("writer_holds.sql"))
        .bind(ADMISSION_LOCK)
        .fetch_all(db)
        .await?)
}

#[derive(Default)]
pub struct PoolBeginMetrics {
    count: AtomicU64,
    micros: AtomicU64,
    max_micros: AtomicU64,
}

impl PoolBeginMetrics {
    fn record(&self, micros: u64) {
        self.micros.fetch_add(micros, Ordering::Relaxed);
        self.max_micros.fetch_max(micros, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
    }

    pub fn counts(&self) -> (u64, u64, u64) {
        (
            self.count.load(Ordering::Relaxed),
            self.micros.load(Ordering::Relaxed),
            self.max_micros.load(Ordering::Relaxed),
        )
    }
}

pub async fn begin_shared(
    pool: &PgPool,
    snapshot: bool,
    metrics: &PoolBeginMetrics,
) -> Result<Transaction<'static, Postgres>, Error> {
    let sql = if snapshot {
        BEGIN_SHARED_SNAPSHOT
    } else {
        BEGIN_SHARED_READ_COMMITTED
    };
    begin_with_sql(pool, sql, Some(metrics)).await
}

/// Take shared admission only when no maintenance writer holds the fence now.
/// A held fence refuses at once with SQLSTATE 55P03 (lock_not_available).
pub(super) async fn begin_shared_now(
    pool: &PgPool,
    snapshot: bool,
    metrics: &PoolBeginMetrics,
) -> Result<Transaction<'static, Postgres>, Error> {
    let sql = if snapshot {
        BEGIN_SHARED_NOW_SNAPSHOT
    } else {
        BEGIN_SHARED_NOW_READ_COMMITTED
    };
    begin_with_sql(pool, sql, Some(metrics)).await
}

pub(super) async fn begin_observation(
    pool: &PgPool,
    metrics: &PoolBeginMetrics,
) -> Result<Transaction<'static, Postgres>, Error> {
    begin_with_sql(pool, BEGIN_OBSERVATION_SNAPSHOT, Some(metrics)).await
}

async fn begin_with_sql(
    pool: &PgPool,
    sql: &'static str,
    metrics: Option<&PoolBeginMetrics>,
) -> Result<Transaction<'static, Postgres>, Error> {
    let started = std::time::Instant::now();
    let result = pool.begin_with(sql).await;
    if let Some(metrics) = metrics {
        let micros = started.elapsed().as_micros().try_into().unwrap_or(u64::MAX);
        metrics.record(micros);
    }
    Ok(result?)
}

pub async fn begin_exclusive(pool: &PgPool) -> Result<Transaction<'static, Postgres>, Error> {
    begin_with_sql(pool, BEGIN_EXCLUSIVE, None).await
}

/// Take after the domain locks and before the first insert that uses
/// record_storage_order. Hold through allocation and commit.
pub async fn lock_record_order(db: &mut PgConnection) -> Result<(), Error> {
    const RECORD_ORDER_LOCK: i64 = 0x434c_5245_434f_5244;
    sqlx::query!("SELECT pg_advisory_xact_lock($1)", RECORD_ORDER_LOCK)
        .execute(db)
        .await?;
    Ok(())
}

/// Project workflow writers share this row, including future claim and Triage fragments.
pub async fn lock_project_work(db: &mut PgConnection, project: &str) -> Result<(), Error> {
    const LOCK: &str =
        "SELECT project_id::text FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE";
    if sqlx::query_scalar::<_, String>(LOCK)
        .bind(project)
        .fetch_optional(&mut *db)
        .await?
        .is_some()
    {
        return Ok(());
    }
    // A historical project can predate the current fence producers. Install
    // the same stable lock row lazily, under the write transaction.
    sqlx::query(
        "INSERT INTO checklist.project_work_fences(project_id)
         SELECT id FROM checklist.projects WHERE id=$1 ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(&mut *db)
    .await?;
    sqlx::query_scalar::<_, String>(LOCK)
        .bind(project)
        .fetch_optional(db)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(())
}

/// Lock one or more project work fences in canonical order in a single statement.
pub async fn lock_projects_work(db: &mut PgConnection, projects: &[&str]) -> Result<(), Error> {
    if projects.is_empty() {
        return Ok(());
    }
    let mut ordered: Vec<&str> = projects.to_vec();
    ordered.sort_unstable();
    ordered.dedup();
    const LOCK_ALL: &str = "SELECT project_id::text FROM checklist.project_work_fences
        WHERE project_id = ANY($1::text[]) ORDER BY project_id FOR UPDATE";
    let locked: Vec<String> = sqlx::query_scalar(LOCK_ALL)
        .bind(&ordered)
        .fetch_all(&mut *db)
        .await?;
    if locked.len() == ordered.len() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO checklist.project_work_fences(project_id)
         SELECT id FROM checklist.projects WHERE id = ANY($1::text[])
         ON CONFLICT DO NOTHING",
    )
    .bind(&ordered)
    .execute(&mut *db)
    .await?;
    let locked: Vec<String> = sqlx::query_scalar(LOCK_ALL)
        .bind(&ordered)
        .fetch_all(db)
        .await?;
    if locked.len() != ordered.len() {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Non-blocking form of `lock_project_work`. Returns `Ok(false)` immediately when
/// another transaction holds the project work fence (SQLSTATE 55P03); on `Ok(false)`
/// the caller's PostgreSQL transaction is aborted and must be rolled back.
pub async fn try_lock_project_work(db: &mut PgConnection, project: &str) -> Result<bool, Error> {
    if let Some(locked) = try_select_project_fence(db, project).await? {
        return Ok(locked);
    }
    sqlx::query(
        "INSERT INTO checklist.project_work_fences(project_id)
         SELECT id FROM checklist.projects WHERE id=$1 ON CONFLICT DO NOTHING",
    )
    .bind(project)
    .execute(&mut *db)
    .await?;
    try_select_project_fence(db, project)
        .await?
        .ok_or(Error::NotFound)
}

/// Raise PostgreSQL SQLSTATE `40001` so the transaction rolls back and retries lock discovery.
pub async fn retry_discovery(db: &mut PgConnection) -> Error {
    match sqlx::query(
        "DO $$ BEGIN RAISE EXCEPTION USING ERRCODE = '40001',
             MESSAGE = 'Lock set changed before work fence'; END $$",
    )
    .execute(db)
    .await
    {
        Err(error) => error.into(),
        Ok(_) => Error::Conflict,
    }
}

async fn try_select_project_fence(
    db: &mut PgConnection,
    project: &str,
) -> Result<Option<bool>, Error> {
    match sqlx::query_scalar::<_, String>(
        "SELECT project_id::text FROM checklist.project_work_fences WHERE project_id=$1 FOR UPDATE NOWAIT",
    )
    .bind(project)
    .fetch_optional(db)
    .await
    {
        Ok(Some(_)) => Ok(Some(true)),
        Ok(None) => Ok(None),
        Err(error) => {
            let error = Error::from(error);
            if error.sqlstate() == Some("55P03") {
                Ok(Some(false))
            } else {
                Err(error)
            }
        }
    }
}
