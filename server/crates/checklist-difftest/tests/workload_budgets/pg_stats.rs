//! Disposable PostgreSQL 19 statistics observer and lock-wait sampler.

use super::window::{DbCounters, ResetBoundaries, StatementCounter};
use super::wire::WorkloadWireProxy;
use sqlx::{PgConnection, PgPool};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
use tokio::task::JoinHandle;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LockWaitSample {
    pub(crate) wait_samples: u64,
    pub(crate) wait_episodes: u64,
    pub(crate) max_wait_ms: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct PgStatProbe {
    pub(crate) db_counters: DbCounters,
    pub(crate) reset_boundaries: ResetBoundaries,
    pub(crate) statements: Option<Vec<StatementCounter>>,
    pub(crate) statements_unavailable: Option<&'static str>,
}

pub(crate) async fn flush_workload_backend(pool: &PgPool, proxy: &WorkloadWireProxy) -> i32 {
    proxy.metrics.set_recording(false);
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_stat_force_next_flush()")
        .fetch_one(pool)
        .await
        .expect("flush workload backend stats");
    proxy.metrics.set_recording(true);
    pid
}

pub(crate) async fn observe_database(
    control: &mut PgConnection,
    db_name: &str,
    workload_pid: i32,
    deploy_started_at: Option<String>,
) -> PgStatProbe {
    sqlx::query("SELECT pg_stat_clear_snapshot()")
        .execute(&mut *control)
        .await
        .expect("clear pg_stat snapshot");
    let (mut db_counters, db_stats_reset) = read_db_counters(control, db_name).await;
    let (blks_read, blks_hit) = read_backend_buffer_io(control, workload_pid).await;
    db_counters.blks_read = blks_read;
    db_counters.blks_hit = blks_hit;
    let (stmts_reset, stmts_dealloc, statements, unavailable) =
        probe_pg_stat_statements(control, db_name).await;
    PgStatProbe {
        db_counters,
        reset_boundaries: ResetBoundaries {
            db_stats_reset,
            pg_stat_statements_reset: stmts_reset,
            pg_stat_statements_dealloc: stmts_dealloc,
            deploy_started_at,
        },
        statements,
        statements_unavailable: unavailable,
    }
}

pub(crate) async fn read_postgres_version(control: &mut PgConnection) -> String {
    sqlx::query_scalar("SHOW server_version")
        .fetch_one(control)
        .await
        .expect("read server_version")
}

pub(crate) async fn read_latest_migration(pool: &PgPool) -> String {
    sqlx::query_scalar(
        "SELECT COALESCE(max(version)::text, 'none') FROM public._sqlx_migrations WHERE success",
    )
    .fetch_one(pool)
    .await
    .unwrap_or_else(|_| "unknown".into())
}

pub(crate) async fn reset_database_stats(pool: &PgPool) {
    sqlx::query("SELECT pg_stat_reset()")
        .execute(pool)
        .await
        .expect("pg_stat_reset on disposable db");
}

pub(crate) struct LockWaitSampler {
    stop: Arc<AtomicBool>,
    task: JoinHandle<LockWaitSample>,
}

impl LockWaitSampler {
    pub(crate) fn start(control_pool: PgPool, db_name: String) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let task = tokio::spawn(sample_lock_waits(control_pool, db_name, flag));
        Self { stop, task }
    }

    pub(crate) async fn finish(self) -> LockWaitSample {
        self.stop.store(true, Ordering::SeqCst);
        self.task.await.expect("lock wait sampler join")
    }
}

async fn sample_lock_waits(
    control_pool: PgPool,
    db_name: String,
    stop: Arc<AtomicBool>,
) -> LockWaitSample {
    let mut sample = LockWaitSample::default();
    let mut in_wait = false;
    while !stop.load(Ordering::Relaxed) {
        let row: Option<(i64, i64)> = sqlx::query_as(
            "SELECT count(*)::bigint,
                    COALESCE(max(EXTRACT(EPOCH FROM (clock_timestamp() - state_change)) * 1000.0)::bigint, 0)
             FROM pg_stat_activity
             WHERE datname = $1 AND wait_event_type = 'Lock'",
        )
        .bind(&db_name)
        .fetch_optional(&control_pool)
        .await
        .ok()
        .flatten();
        if let Some((waiting, wait_ms)) = row {
            update_wait_state(&mut sample, &mut in_wait, waiting, wait_ms);
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    sample
}

fn update_wait_state(sample: &mut LockWaitSample, in_wait: &mut bool, waiting: i64, wait_ms: i64) {
    if waiting > 0 {
        sample.wait_samples += 1;
        if !*in_wait {
            sample.wait_episodes += 1;
            *in_wait = true;
        }
        sample.max_wait_ms = sample.max_wait_ms.max(wait_ms.max(0) as u64);
    } else {
        *in_wait = false;
    }
}

async fn read_db_counters(
    control: &mut PgConnection,
    db_name: &str,
) -> (DbCounters, Option<String>) {
    type RawRow = (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        Option<String>,
    );
    let r: RawRow = sqlx::query_as(
        "SELECT xact_commit, xact_rollback, blks_read, blks_hit,
                tup_returned, tup_fetched, tup_inserted, tup_updated, tup_deleted,
                temp_files, temp_bytes, deadlocks, conflicts,
                to_char(stats_reset AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')
         FROM pg_stat_database
         WHERE datname = $1",
    )
    .bind(db_name)
    .fetch_one(control)
    .await
    .expect("read pg_stat_database");
    let counters = DbCounters {
        xact_commit: r.0.max(0) as u64,
        xact_rollback: r.1.max(0) as u64,
        blks_read: r.2.max(0) as u64,
        blks_hit: r.3.max(0) as u64,
        tup_returned: r.4.max(0) as u64,
        tup_fetched: r.5.max(0) as u64,
        tup_inserted: r.6.max(0) as u64,
        tup_updated: r.7.max(0) as u64,
        tup_deleted: r.8.max(0) as u64,
        temp_files: r.9.max(0) as u64,
        temp_bytes: r.10.max(0) as u64,
        deadlocks: r.11.max(0) as u64,
        conflicts: r.12.max(0) as u64,
    };
    (counters, r.13)
}

async fn read_backend_buffer_io(control: &mut PgConnection, workload_pid: i32) -> (u64, u64) {
    let (reads, hits): (i64, i64) = sqlx::query_as(
        "SELECT COALESCE(SUM(reads), 0)::bigint, COALESCE(SUM(hits), 0)::bigint
         FROM pg_stat_get_backend_io($1)
         WHERE object IN ('relation', 'temp relation')",
    )
    .bind(workload_pid)
    .fetch_one(control)
    .await
    .expect("read pg_stat_get_backend_io");
    (reads.max(0) as u64, hits.max(0) as u64)
}

async fn probe_pg_stat_statements(
    control: &mut PgConnection,
    db_name: &str,
) -> (
    Option<String>,
    Option<u64>,
    Option<Vec<StatementCounter>>,
    Option<&'static str>,
) {
    let preloaded: String = sqlx::query_scalar("SHOW shared_preload_libraries")
        .fetch_one(&mut *control)
        .await
        .unwrap_or_default();
    if !preloaded.contains("pg_stat_statements") {
        return (None, None, None, Some("pg_stat_statements_not_preloaded"));
    }
    let info: Result<(Option<String>, i64), _> = sqlx::query_as(
        "SELECT to_char(stats_reset AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"'),
                dealloc
         FROM pg_stat_statements_info",
    )
    .fetch_one(&mut *control)
    .await;
    let Ok((reset, dealloc)) = info else {
        return (None, None, None, Some("pg_stat_statements_not_installed"));
    };
    type RawStmtRow = (i64, i64, i64, i64, i64, i64);
    let rows: Result<Vec<RawStmtRow>, _> = sqlx::query_as(
        "SELECT s.queryid, s.calls, s.rows,
                s.shared_blks_hit, s.shared_blks_read, s.temp_blks_written
         FROM pg_stat_statements s
         JOIN pg_database d ON d.oid = s.dbid
         WHERE d.datname = $1",
    )
    .bind(db_name)
    .fetch_all(&mut *control)
    .await;
    match rows {
        Ok(list) => {
            let parsed = list
                .into_iter()
                .map(|r| StatementCounter {
                    queryid: r.0,
                    calls: r.1.max(0) as u64,
                    rows: r.2.max(0) as u64,
                    shared_blks_hit: r.3.max(0) as u64,
                    shared_blks_read: r.4.max(0) as u64,
                    temp_blks_written: r.5.max(0) as u64,
                })
                .collect();
            (reset, Some(dealloc.max(0) as u64), Some(parsed), None)
        }
        Err(_) => (
            reset,
            Some(dealloc.max(0) as u64),
            None,
            Some("pg_stat_statements_unreadable"),
        ),
    }
}
