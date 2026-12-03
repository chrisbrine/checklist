use crate::assembly::Assembly;
use std::time::Duration;

pub(super) async fn wait_for_work_waiters(server: &Assembly, count: i64) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
                 AND wait_event_type='Lock' AND query LIKE '%project_work_fences%FOR UPDATE%'",
            )
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
            if waiting >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("assembled requests reached the shared project work fence");
}
