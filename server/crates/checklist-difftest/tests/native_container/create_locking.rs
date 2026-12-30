use super::*;
use checklist_store_identity::broker::lock_container_project_grants;
use sqlx::{PgConnection, Postgres, Transaction};
use std::time::Duration;
use tokio::time::{Instant, sleep, timeout};

#[checklist_test_pg::pg_test]
async fn agent_create_and_owner_scope_replacement_serialize_before_authority_locks() {
    let case = Case::new("claude", false, false).await;
    let mut gate = case.fixture.pool.begin().await.unwrap();
    lock_container_project_grants(&mut gate).await.unwrap();

    let (status, reply) = timeout(Duration::from_secs(12), run_writers(&case, gate))
        .await
        .expect("bounded create and replacement");
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["data"]["caller_access"], true, "{reply}");
    assert_eq!(count_named(&case).await, 1);
    let project = reply["data"]["id"].as_str().unwrap();
    assert_owner_projects(&case, &[PROJECT, OTHER_PROJECT, project]).await;
    case.assert_projects(&[PROJECT, OTHER_PROJECT, project])
        .await;
}

async fn run_writers(case: &Case, gate: Transaction<'_, Postgres>) -> (StatusCode, Value) {
    let args = create_args();
    let (created, ()) = tokio::join!(
        create(case, &case.root, &args),
        replace_after_create_waits(case, gate),
    );
    created
}

async fn replace_after_create_waits(case: &Case, mut gate: Transaction<'_, Postgres>) {
    wait_for_writers(&mut gate, 1).await;
    assert_creator_authority_unlocked(&mut gate, &case.root.issuer_id).await;
    tokio::join!(
        case.http
            .replace_scope(&case.fixture, MACHINE_ID, &["full"], Some(true)),
        release_when_both_wait(gate),
    );
}

async fn release_when_both_wait(mut gate: Transaction<'_, Postgres>) {
    wait_for_writers(&mut gate, 2).await;
    gate.commit().await.unwrap();
}

async fn wait_for_writers(db: &mut PgConnection, wanted: i64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks
             WHERE locktype='advisory' AND NOT granted
               AND pg_backend_pid()=ANY(pg_blocking_pids(pid))",
        )
        .fetch_one(&mut *db)
        .await
        .unwrap();
        if waiting == wanted {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "expected {wanted} command transactions at the shared advisory lock"
        );
        sleep(Duration::from_millis(10)).await;
    }
}

async fn assert_creator_authority_unlocked(db: &mut PgConnection, session: &str) {
    // The old order held these shares while waiting for the advisory lock.
    // NOWAIT exposes that inversion before admission can mask it with a retry.
    sqlx::query(
        "SELECT b.session_id FROM checklist.identity_broker_sessions b
         JOIN checklist.project_grants g ON g.issuer_id=b.session_id
         WHERE b.session_id=$1 AND g.project_id=$2 FOR UPDATE OF b,g NOWAIT",
    )
    .bind(session)
    .bind(PROJECT)
    .fetch_one(db)
    .await
    .expect("creation must wait before locking its broker and home grant");
}
