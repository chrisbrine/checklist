//! Opt-in production-size before/after measurement for CL-888 on disposable PG 19
//! matching live Nalgrove shape (~145k commands, ~43k operations, ~650 detached
//! payloads ~320 MB, 4 >2 MiB epic_unproven_sources, 8 ready + 2 CLAIM_CONFLICT-blocked
//! due tickets, plus 4 trickle-purge tickets due in 2 hours).

use super::benchmark_seed::{bench_ticket_keys, seed_production_shape};
use super::fixture::{init_purge_fixture, seed_sweep_at_project};
use super::identity_fixture::{Fixture, PROJECT};
use checklist_store_retention::retention_records::lifecycle::prescan_shared_previews;
use sqlx::{PgConnection, PgPool};
use std::collections::HashSet;
use std::time::Instant;

const OLD_PAGE_SQL: &str = concat!(
    "-- One page of terminal receipts in the store: primary keys after ($4,$5) and\n",
    "-- up to ($6,$7). A NULL bound leaves that side open.\n",
    "WITH candidates AS NOT MATERIALIZED (\n",
    "    SELECT c.* FROM checklist.commands c\n",
    "    WHERE c.state IN ('succeeded','failed')\n",
    "      AND ($4::text IS NULL OR (c.principal,c.command_id) > ($4::text COLLATE \"C\",$5::text COLLATE \"C\"))\n",
    "      AND ($6::text IS NULL OR (c.principal,c.command_id) <= ($6::text COLLATE \"C\",$7::text COLLATE \"C\"))\n",
    ")\n",
    include_str!("../../../checklist-store-retention/src/retention_records/receipts_match.sql")
);

const OLD_BOUND_SQL: &str = "SELECT principal::text,command_id::text FROM checklist.commands \
    WHERE $1::text IS NULL OR (principal,command_id) > ($1::text COLLATE \"C\",$2::text COLLATE \"C\") \
    ORDER BY principal,command_id OFFSET $3 LIMIT 1";

#[derive(sqlx::FromRow)]
struct StatRow {
    query: String,
    calls: i64,
    total_ms: f64,
    mean_ms: f64,
    max_ms: f64,
    blks_hit: i64,
    blks_read: i64,
}

#[derive(sqlx::FromRow)]
struct TableRead {
    relname: String,
    seq_tup_read: i64,
    idx_tup_fetch: i64,
}

pub(crate) async fn run_production_size_before_after() {
    let f = init_purge_fixture().await;
    sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .execute(&f.pool)
        .await
        .expect("pg_stat_statements must be preloaded on benchmark PG 19");

    let t_seed = Instant::now();
    seed_production_shape(&f.pool).await;
    println!("SEED_DONE elapsed_ms={}", t_seed.elapsed().as_millis());

    let db_name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    print_table_sizes(&f.pool, &db_name).await;

    let ticket_keys = bench_ticket_keys();
    for run in 1..=2 {
        measure_before(&f.pool, &ticket_keys, run).await;
    }

    measure_after(&f, 1).await;
    drop(f);

    let f2 = init_purge_fixture().await;
    sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
        .execute(&f2.pool)
        .await
        .expect("pg_stat_statements must be preloaded on benchmark PG 19");
    seed_production_shape(&f2.pool).await;
    measure_after(&f2, 2).await;
}

async fn print_table_sizes(pool: &PgPool, db_name: &str) {
    let (cmds, ops, pays, pay_bytes, unprov): (i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.commands),
                (SELECT count(*) FROM checklist.operations),
                (SELECT count(*) FROM checklist.commands WHERE payload_id IS NOT NULL),
                (SELECT COALESCE(sum(p.bytes),0)::bigint FROM checklist.commands c
                 JOIN checklist.payloads p ON p.id=c.payload_id),
                (SELECT count(*) FROM checklist.epic_unproven_sources)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    println!(
        "SHAPE db={db_name} commands={cmds} operations={ops} detached_cmds={pays} detached_bytes={pay_bytes} epic_unproven_sources={unprov}"
    );
}

async fn reset_stats(pool: &PgPool) {
    sqlx::query("SELECT pg_stat_statements_reset()")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("SELECT pg_stat_reset()")
        .execute(pool)
        .await
        .unwrap();
}

async fn report_stats(pool: &PgPool, label: &str, wall_ms: u128) {
    let rows: Vec<StatRow> = sqlx::query_as(
        "SELECT left(regexp_replace(query, '\\s+', ' ', 'g'), 110) AS query,
                calls, total_exec_time AS total_ms, mean_exec_time AS mean_ms,
                max_exec_time AS max_ms, shared_blks_hit AS blks_hit, shared_blks_read AS blks_read
         FROM pg_stat_statements
         WHERE dbid = (SELECT oid FROM pg_database WHERE datname = current_database())
           AND query NOT LIKE '%pg_stat%'
         ORDER BY shared_blks_hit + shared_blks_read DESC
         LIMIT 15",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let total_calls: i64 = rows.iter().map(|r| r.calls).sum();
    let total_bufs: i64 = rows.iter().map(|r| r.blks_hit + r.blks_read).sum();
    let tbls: Vec<TableRead> = sqlx::query_as(
        "SELECT relname::text, COALESCE(seq_tup_read,0)::bigint AS seq_tup_read,
                COALESCE(idx_tup_fetch,0)::bigint AS idx_tup_fetch
         FROM pg_stat_user_tables
         WHERE schemaname='checklist'
           AND relname IN ('commands','operations','payload_parts','epic_unproven_sources')
         ORDER BY relname",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    println!(
        "=== {label} wall_ms={wall_ms} top15_calls={total_calls} top15_buffers={total_bufs} ==="
    );
    for t in tbls {
        println!(
            "  TABLE {} seq_tup_read={} idx_tup_fetch={} total_rows={}",
            t.relname,
            t.seq_tup_read,
            t.idx_tup_fetch,
            t.seq_tup_read + t.idx_tup_fetch
        );
    }
    for r in rows {
        println!(
            "  SQL calls={} bufs={} (hit={} read={}) mean_ms={:.2} max_ms={:.2} total_ms={:.1} :: {}",
            r.calls,
            r.blks_hit + r.blks_read,
            r.blks_hit,
            r.blks_read,
            r.mean_ms,
            r.max_ms,
            r.total_ms,
            r.query
        );
    }
}

async fn measure_before(pool: &PgPool, ticket_keys: &[Vec<String>], run: usize) {
    reset_stats(pool).await;
    let started = Instant::now();
    for keys in ticket_keys {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SET LOCAL TRANSACTION ISOLATION LEVEL REPEATABLE READ")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("SET LOCAL plan_cache_mode = force_generic_plan")
            .execute(&mut *tx)
            .await
            .unwrap();
        let target_set: HashSet<String> = keys.iter().cloned().collect();
        let _ = prescan_shared_previews(&mut tx, target_set).await.unwrap();
        run_old_all_pages(&mut tx, PROJECT, keys).await;
        tx.commit().await.unwrap();
    }
    report_stats(
        pool,
        &format!("BEFORE_RUN_{run} (10 tickets: 8 ready + 2 blocked)"),
        started.elapsed().as_millis(),
    )
    .await;
}

async fn run_old_all_pages(db: &mut PgConnection, project: &str, keys: &[String]) {
    let mut after: Option<(String, String)> = None;
    loop {
        let (fp, fi) = after.clone().unzip();
        let end: Option<(String, String)> = sqlx::query_as(OLD_BOUND_SQL)
            .bind(&fp)
            .bind(&fi)
            .bind(4_999_i64)
            .fetch_optional(&mut *db)
            .await
            .unwrap();
        let (tp, ti) = end.clone().unzip();
        let _rows: Vec<(String, String, bool)> = sqlx::query_as(OLD_PAGE_SQL)
            .bind(project)
            .bind(keys)
            .bind(20_001_i64)
            .bind(&fp)
            .bind(&fi)
            .bind(&tp)
            .bind(&ti)
            .fetch_all(&mut *db)
            .await
            .unwrap();
        if end.is_none() {
            break;
        }
        after = end;
    }
}

async fn measure_after(f: &Fixture, run: usize) {
    reset_stats(&f.pool).await;
    let started = Instant::now();
    for _ in 0..8 {
        f.store.retention_scan_turn().await.unwrap();
        let done: bool = sqlx::query_scalar(
            "SELECT (details->>'tickets_complete')::boolean FROM checklist.internal_receipts
             WHERE id='ticket-retention-sweep' AND family='ticket-retention-sweep'",
        )
        .fetch_one(&f.pool)
        .await
        .unwrap();
        if done {
            break;
        }
    }
    let wall = started.elapsed().as_millis();
    let purged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND id LIKE 'bench-ready-%' AND purged",
    )
    .bind(PROJECT)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(purged, 8, "all 8 ready tickets must purge");
    let kept: i64 = sqlx::query_scalar(
        "SELECT count(DISTINCT j.task_id) FROM checklist.storage_jobs j
         JOIN checklist.storage_job_items i ON i.job_id=j.id
         WHERE j.project_id=$1 AND j.task_id LIKE 'bench-blk-%' AND j.kind='ticket_cleanup_pass'
           AND i.descriptor->>'reason'='CLAIM_CONFLICT'",
    )
    .bind(PROJECT)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(kept, 2, "both CLAIM_CONFLICT tickets must record keep pass");
    report_stats(
        &f.pool,
        &format!("AFTER_RUN_{run} (10 tickets: 8 ready + 2 blocked)"),
        wall,
    )
    .await;
    measure_after_trickle(f, run).await;
}

async fn measure_after_trickle(f: &Fixture, run: usize) {
    reset_stats(&f.pool).await;
    let tr_started = Instant::now();
    for i in 1..=4 {
        let tid = format!("bench-trickle-{i:02}");
        sqlx::query(
            "UPDATE checklist.tickets
             SET updated_at=updated_at-interval '4 hours',
                 closed_at=closed_at-interval '4 hours',
                 close_activity_at=close_activity_at-interval '4 hours'
             WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(&tid)
        .execute(&f.pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE checklist.messages SET created_at=created_at-interval '4 hours'
             WHERE project_id=$1 AND task_id=$2",
        )
        .bind(PROJECT)
        .bind(&tid)
        .execute(&f.pool)
        .await
        .unwrap();
        seed_sweep_at_project(&f.pool, PROJECT).await;
        wait_for_trickle_purge(f, &tid).await;
    }
    let purged: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.tickets WHERE project_id=$1 AND id LIKE 'bench-trickle-%' AND purged",
    )
    .bind(PROJECT)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(purged, 4, "all 4 trickle tickets must purge");
    report_stats(
        &f.pool,
        &format!("AFTER_TRICKLE_RUN_{run} (4 sequential trickle tickets)"),
        tr_started.elapsed().as_millis(),
    )
    .await;
}

async fn wait_for_trickle_purge(f: &Fixture, tid: &str) {
    for _ in 0..4 {
        f.store.retention_scan_turn().await.unwrap();
        let p: bool = sqlx::query_scalar(
            "SELECT purged FROM checklist.tickets WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(tid)
        .fetch_one(&f.pool)
        .await
        .unwrap();
        if p {
            break;
        }
    }
}
