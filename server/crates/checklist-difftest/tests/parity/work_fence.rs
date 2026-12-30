use crate::assembly::Assembly;
use std::time::Duration;

async fn poll_work_waiters(pool: &sqlx::PgPool, count: i64) {
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
             AND wait_event_type='Lock' AND query LIKE '%project_work_fences%FOR UPDATE%'",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting >= count {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

pub(super) async fn wait_for_work_waiters(server: &Assembly, count: i64) {
    tokio::time::timeout(
        Duration::from_secs(5),
        poll_work_waiters(&server.db.pool, count),
    )
    .await
    .expect("assembled requests reached the shared project work fence");
}
