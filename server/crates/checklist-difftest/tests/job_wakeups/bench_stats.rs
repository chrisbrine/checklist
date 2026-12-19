//! Database-side counters for one benchmark store: commits and active time from
//! pg_stat_database, and the claim and horizon statements from pg_stat_statements
//! when the server preloads it. Every counter is scoped to the store's database.

use super::identity_fixture::Fixture;
use std::time::Duration;

/// Idle backends flush their statistics within PGSTAT_IDLE_INTERVAL (10 s).
const FLUSH: Duration = Duration::from_secs(11);

const DATABASE: &str = "SELECT xact_commit, xact_rollback, active_time::float8
    FROM pg_stat_database WHERE datname=current_database()";

const STATEMENTS: &str = "SELECT CASE WHEN query LIKE 'WITH due AS%' THEN 'claim'
           WHEN query LIKE 'SELECT j.kind::text AS kind%' THEN 'horizon'
           WHEN query LIKE 'WITH orphaned AS%' THEN 'reclaim' ELSE 'other' END AS statement,
       sum(calls)::int8, sum(rows)::int8, sum(total_exec_time)::float8
    FROM pg_stat_statements
    WHERE dbid=(SELECT oid FROM pg_database WHERE datname=current_database())
    GROUP BY 1 ORDER BY 1";

pub(crate) struct Stats {
    start: (i64, i64, f64),
    statements: bool,
}

impl Stats {
    pub(crate) async fn open(f: &Fixture) -> Self {
        let statements = sqlx::query("CREATE EXTENSION IF NOT EXISTS pg_stat_statements")
            .execute(&f.pool)
            .await
            .is_ok()
            && sqlx::query(
                "SELECT pg_stat_statements_reset(0, (SELECT oid FROM pg_database
                     WHERE datname=current_database()), 0)",
            )
            .execute(&f.pool)
            .await
            .is_ok();
        tokio::time::sleep(FLUSH).await;
        let start = sqlx::query_as(DATABASE).fetch_one(&f.pool).await.unwrap();
        Self { start, statements }
    }

    pub(crate) async fn report(&self, f: &Fixture, mode: &str) {
        tokio::time::sleep(FLUSH).await;
        let (commits, rollbacks, active): (i64, i64, f64) =
            sqlx::query_as(DATABASE).fetch_one(&f.pool).await.unwrap();
        let database: String = sqlx::query_scalar("SELECT current_database()")
            .fetch_one(&f.pool)
            .await
            .unwrap();
        println!(
            "{mode:7} database {database}: commits={} rollbacks={} active_ms={:.1}",
            commits - self.start.0,
            rollbacks - self.start.1,
            active - self.start.2
        );
        if !self.statements {
            println!("{mode:7} pg_stat_statements unavailable");
            return;
        }
        let rows: Vec<(String, i64, i64, f64)> =
            sqlx::query_as(STATEMENTS).fetch_all(&f.pool).await.unwrap();
        for (statement, calls, rows, ms) in rows {
            println!("{mode:7} statement {statement:8} calls={calls} rows={rows} exec_ms={ms:.1}");
        }
    }
}
