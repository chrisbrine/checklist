//! PostgreSQL row-stat and Linux process-memory instrumentation for CL-716 scale tests.

use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::fs;

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct MemSnapshot {
    pub(super) vm_rss_kb: u64,
    pub(super) vm_hwm_kb: u64,
    pub(super) rss_anon_kb: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct TableRows {
    pub(super) events: i64,
    pub(super) messages: i64,
    pub(super) tickets: i64,
    pub(super) triages: i64,
    pub(super) total: i64,
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) struct DbStats {
    pub(super) tup_returned: i64,
    pub(super) tup_fetched: i64,
    pub(super) blks_hit: i64,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CallMetrics {
    pub(super) elapsed_ms: f64,
    pub(super) mem_before: MemSnapshot,
    pub(super) mem_after: MemSnapshot,
    pub(super) rows: TableRows,
    pub(super) db: DbStats,
}

pub(super) async fn single_conn_pool(pool: &PgPool) -> PgPool {
    let opts = (*pool.connect_options()).clone();
    PgPoolOptions::new()
        .max_connections(1)
        .min_connections(1)
        .connect_with(opts)
        .await
        .unwrap()
}

pub(super) async fn reset_pg_stats(pool: &PgPool) {
    let _ = sqlx::query("SELECT pg_stat_reset(), pg_stat_clear_snapshot()")
        .execute(pool)
        .await;
}

pub(super) fn read_mem_snapshot() -> MemSnapshot {
    let text = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let parse = |prefix: &str| -> u64 {
        text.lines()
            .find_map(|line| line.strip_prefix(prefix))
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|num| num.parse::<u64>().ok())
            .unwrap_or(0)
    };
    MemSnapshot {
        vm_rss_kb: parse("VmRSS:"),
        vm_hwm_kb: parse("VmHWM:"),
        rss_anon_kb: parse("RssAnon:"),
    }
}

pub(super) async fn read_table_rows(pool: &PgPool) -> TableRows {
    let _ = sqlx::query("SELECT pg_stat_clear_snapshot()")
        .execute(pool)
        .await;
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT relname::text, COALESCE(seq_tup_read,0) + COALESCE(idx_tup_fetch,0)
         FROM pg_stat_user_tables WHERE schemaname = 'checklist'",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut out = TableRows::default();
    for (name, count) in rows {
        out.total += count;
        if name.starts_with("events") {
            out.events += count;
        } else if name == "messages" {
            out.messages += count;
        } else if name == "tickets" {
            out.tickets += count;
        } else if name == "triages" {
            out.triages += count;
        }
    }
    out
}

pub(super) async fn read_db_stats(pool: &PgPool) -> DbStats {
    let (tup_returned, tup_fetched, blks_hit): (i64, i64, i64) = sqlx::query_as(
        "SELECT COALESCE(tup_returned,0), COALESCE(tup_fetched,0), COALESCE(blks_hit,0)
         FROM pg_stat_database WHERE datname = current_database()",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    DbStats {
        tup_returned,
        tup_fetched,
        blks_hit,
    }
}

pub(super) fn diff_table_rows(a: TableRows, b: TableRows) -> TableRows {
    TableRows {
        events: b.events - a.events,
        messages: b.messages - a.messages,
        tickets: b.tickets - a.tickets,
        triages: b.triages - a.triages,
        total: b.total - a.total,
    }
}

pub(super) fn diff_db_stats(a: DbStats, b: DbStats) -> DbStats {
    DbStats {
        tup_returned: b.tup_returned - a.tup_returned,
        tup_fetched: b.tup_fetched - a.tup_fetched,
        blks_hit: b.blks_hit - a.blks_hit,
    }
}

pub(super) fn log_metric(scenario: &str, projects: usize, reply: &Value, m: CallMetrics) {
    let line = json!({
        "scenario": scenario,
        "projects": projects,
        "returned": reply["count"],
        "has_more": reply["has_more"],
        "elapsed_ms": (m.elapsed_ms * 100.0).round() / 100.0,
        "rss_before_kb": m.mem_before.vm_rss_kb,
        "rss_after_kb": m.mem_after.vm_rss_kb,
        "hwm_before_kb": m.mem_before.vm_hwm_kb,
        "hwm_after_kb": m.mem_after.vm_hwm_kb,
        "hwm_delta_kb": m.mem_after.vm_hwm_kb.saturating_sub(m.mem_before.vm_hwm_kb),
        "rss_anon_delta_kb": m.mem_after.rss_anon_kb.saturating_sub(m.mem_before.rss_anon_kb),
        "tbl_events_rows": m.rows.events,
        "tbl_messages_rows": m.rows.messages,
        "tbl_tickets_rows": m.rows.tickets,
        "tbl_triages_rows": m.rows.triages,
        "tbl_total_rows": m.rows.total,
        "db_tup_returned": m.db.tup_returned,
        "db_tup_fetched": m.db.tup_fetched,
        "db_blks_hit": m.db.blks_hit,
    });
    println!("CL716_METRIC {line}");
}
