//! Hold one table ahead of each transaction of a retention operation. Each
//! time a statement waits for it, record that statement and whether another
//! session can take the corpus fence, then let that transaction through.

use sqlx::{PgPool, Postgres, Transaction};
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// One time a retention statement waited for the gated table.
pub(crate) struct TableWait {
    pub(crate) fence_free: bool,
    pub(crate) query: String,
}

/// Run `op` while this session holds `table` exclusively ahead of each `op`
/// transaction, and return every wait for it.
pub(crate) async fn table_waits<T>(
    pool: &PgPool,
    table: &'static str,
    op: impl Future<Output = T>,
) -> (T, Vec<TableWait>) {
    let done = AtomicBool::new(false);
    let gate = lock_table(pool, table).await;
    let run = async {
        let output = op.await;
        done.store(true, Ordering::SeqCst);
        output
    };
    tokio::join!(run, watch_table(pool, table, &done, gate))
}

/// Record each wait for `table` and let that transaction through, until
/// `done` is set and nothing waits.
async fn watch_table(
    pool: &PgPool,
    table: &'static str,
    done: &AtomicBool,
    mut gate: Transaction<'static, Postgres>,
) -> Vec<TableWait> {
    let mut waits = Vec::new();
    loop {
        if let Some(query) = waiting_on(pool, table).await {
            let fence_free = corpus_fence_free(pool).await;
            waits.push(TableWait { fence_free, query });
            gate.commit().await.unwrap();
            // Granted when that transaction ends, ahead of the next one.
            gate = lock_table(pool, table).await;
            continue;
        }
        if done.load(Ordering::SeqCst) {
            gate.commit().await.unwrap();
            return waits;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

async fn lock_table(pool: &PgPool, table: &'static str) -> Transaction<'static, Postgres> {
    let mut gate = pool.begin().await.unwrap();
    // `table` is one of the callers' fixed table names.
    let lock = format!("LOCK TABLE {table} IN ACCESS EXCLUSIVE MODE");
    sqlx::query(sqlx::AssertSqlSafe(lock))
        .execute(&mut *gate)
        .await
        .unwrap();
    gate
}

async fn corpus_fence_free(pool: &PgPool) -> bool {
    let mut probe = pool.begin().await.unwrap();
    let free = sqlx::query(
        "SELECT 1 FROM checklist.epic_reference_fence WHERE singleton FOR SHARE NOWAIT",
    )
    .execute(&mut *probe)
    .await
    .is_ok();
    probe.rollback().await.unwrap();
    free
}

async fn waiting_on(pool: &PgPool, table: &'static str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT a.query FROM pg_locks l JOIN pg_stat_activity a ON a.pid=l.pid
         WHERE l.locktype='relation' AND l.relation=$1::regclass
           AND NOT l.granted AND a.datname=current_database()
         LIMIT 1",
    )
    .bind(table)
    .fetch_optional(pool)
    .await
    .unwrap()
}
