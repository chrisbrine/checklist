use crate::suite_existing_machine_grants::identity_fixture::PROJECT;
use sqlx::{PgConnection, PgPool};
use std::time::Duration;
use tokio::{task::JoinHandle, time};

const WAIT_LIMIT: Duration = Duration::from_secs(5);
const QUERY_LIMIT: Duration = Duration::from_secs(12);

pub(super) async fn assert_grant_write_order(pool: &PgPool, session: &str) {
    let mut writer = pool.begin().await.unwrap();
    let writer_pid = backend_pid(&mut writer).await;
    sqlx::query(
        "SELECT session_id FROM checklist.identity_broker_sessions WHERE session_id=$1 FOR UPDATE",
    )
    .bind(session)
    .fetch_one(&mut *writer)
    .await
    .unwrap();

    let (reader_pid, reader) = start_object_reader(pool, session).await;
    let waits_on_writer = wait_for_conflict(&mut writer, writer_pid, reader_pid).await;
    // The reader must be waiting before it can hold this project-grant row.
    // This mirrors the order used by a concurrent replacement writer.
    let grant = sqlx::query(
        "SELECT issuer_id FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 FOR UPDATE NOWAIT",
    )
    .bind(PROJECT)
    .bind(session)
    .fetch_one(&mut *writer)
    .await;
    writer.rollback().await.unwrap();
    let permitted = reader.await.unwrap();
    assert!(
        waits_on_writer,
        "object reader did not wait on the broker row"
    );
    grant.expect("object reader must wait before locking the agent's project grant");
    assert!(permitted, "object read must still succeed after release");
}

async fn backend_pid(db: &mut PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(db)
        .await
        .unwrap()
}

async fn start_object_reader(pool: &PgPool, session: &str) -> (i32, JoinHandle<bool>) {
    let mut reader = pool.acquire().await.unwrap();
    let reader_pid = backend_pid(&mut reader).await;
    let session = session.to_owned();
    let task = tokio::spawn(async move {
        time::timeout(
            QUERY_LIMIT,
            sqlx::query_scalar(
                "SELECT EXISTS(SELECT FROM checklist.object_authority($1,$2,false,'worker','settings_read',false))",
            )
            .bind(&session)
            .bind(PROJECT)
            .fetch_one(&mut *reader),
        )
        .await
        .expect("bounded object read")
        .expect("object authority result")
    });
    (reader_pid, task)
}

async fn wait_for_conflict(db: &mut PgConnection, holder: i32, waiter: i32) -> bool {
    time::timeout(WAIT_LIMIT, poll_for_conflict(db, holder, waiter))
        .await
        .is_ok()
}

async fn poll_for_conflict(db: &mut PgConnection, holder: i32, waiter: i32) {
    loop {
        let blocked: bool = sqlx::query_scalar("SELECT $1 = ANY(pg_blocking_pids($2))")
            .bind(holder)
            .bind(waiter)
            .fetch_one(&mut *db)
            .await
            .unwrap();
        if blocked {
            return;
        }
        time::sleep(Duration::from_millis(20)).await;
    }
}
