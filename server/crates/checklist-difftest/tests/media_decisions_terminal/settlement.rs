//! CL-828: every round deletion ends. One that waited for another still runs, and one whose job
//! failed for good does not stay open in front of the next.

use crate::deletions::{Deletions, SLICE};
use sqlx::PgPool;
use uuid::Uuid;

async fn job(db: &PgPool, operation: Uuid) -> (String, Option<String>) {
    sqlx::query_as("SELECT state,last_error_code FROM checklist.worker_jobs WHERE target_id=$1")
        .bind(operation.to_string())
        .fetch_one(db)
        .await
        .unwrap()
}

#[checklist_test_pg::pg_test]
async fn two_deletions_in_a_row_both_finish() {
    let deletions = Deletions::new(SLICE).await;
    let first = deletions.canceled_round("First of two").await;
    let second = deletions.canceled_round("Second of two").await;
    // Both are accepted before either runs, so the second waits while the first advances the epoch.
    let operations = [
        deletions.delete(&first).await,
        deletions.delete(&second).await,
    ];
    for (operation, round) in operations.into_iter().zip([&first, &second]) {
        let ended = deletions.finish(operation).await;
        assert_eq!(ended, ("succeeded".into(), None));
        let state = deletions.round_state(round).await;
        assert_eq!(state.as_deref(), Some("tombstone"));
    }
}

#[checklist_test_pg::pg_test]
async fn a_deletion_ends_with_the_code_of_its_failed_job() {
    let deletions = Deletions::new(SLICE).await;
    let db = deletions.pool();
    let first = deletions.canceled_round("Fails").await;
    let second = deletions.canceled_round("Waits behind the failure").await;
    let failing = deletions.delete(&first).await;
    let waiting = deletions.delete(&second).await;
    let away = "ALTER TABLE checklist.query_snapshots RENAME TO query_snapshots_away";
    sqlx::query(away).execute(db).await.unwrap();
    deletions.turn().await.unwrap_err();
    // The job retries, so the operation stays open.
    assert_eq!(deletions.outcome(failing).await, ("running".into(), None));
    assert_eq!(job(db, failing).await.0, "ready");

    sqlx::query("UPDATE checklist.worker_jobs SET attempt_count=3 WHERE target_id=$1")
        .bind(failing.to_string())
        .execute(db)
        .await
        .unwrap();
    deletions.turn().await.unwrap_err();
    let code = Some("STORE_UNAVAILABLE".to_owned());
    assert_eq!(job(db, failing).await, ("failed".into(), code.clone()));
    assert_eq!(deletions.outcome(failing).await, ("failed".into(), code));

    let back = "ALTER TABLE checklist.query_snapshots_away RENAME TO query_snapshots";
    sqlx::query(back).execute(db).await.unwrap();
    let next = deletions.finish(waiting).await;
    assert_eq!(next, ("succeeded".into(), None));
    let again = deletions.delete(&first).await;
    assert_eq!(deletions.finish(again).await, ("succeeded".into(), None));
}

/// Leave a deletion the way production was left: started, with a job that no worker claims again.
async fn strand(db: &PgPool, operation: Uuid, state: &str, code: &str) {
    for sql in [
        "UPDATE checklist.operations SET state='running',started_at=clock_timestamp()
         WHERE id=$1::uuid AND $2<>'' AND $3<>''",
        "UPDATE checklist.worker_jobs SET state=$2,last_error_code=$3 WHERE target_id=$1",
    ] {
        sqlx::query(sql)
            .bind(operation.to_string())
            .bind(state)
            .bind(code)
            .execute(db)
            .await
            .unwrap();
    }
}

#[checklist_test_pg::pg_test]
async fn maintenance_ends_a_deletion_that_was_left_open() {
    let deletions = Deletions::new(SLICE).await;
    let db = deletions.pool();
    let store = &deletions.h.fixture.store;
    let left = deletions.canceled_round("Left open").await;
    // A job that waits for an import is suspended too. It is not at its end.
    let operation = deletions.delete(&left).await;
    strand(db, operation, "suspended", "MEDIA_IMPORT_RECOVERY").await;
    assert_eq!(store.settle_failed_deletions().await.unwrap(), 0);
    assert_eq!(deletions.outcome(operation).await.0, "running");

    for (operation, state, code) in [
        (Some(operation), "failed", "STORE_UNAVAILABLE"),
        (None, "suspended", "WORKER_ATTEMPTS_EXHAUSTED"),
    ] {
        let operation = match operation {
            Some(open) => open,
            None => deletions.delete(&left).await,
        };
        strand(db, operation, state, code).await;
        assert_eq!(store.settle_failed_deletions().await.unwrap(), 1);
        assert_eq!(store.settle_failed_deletions().await.unwrap(), 0);
        let ended = deletions.outcome(operation).await;
        assert_eq!(ended, ("failed".into(), Some(code.into())));
        assert_eq!(job(db, operation).await.0, "failed");
    }
    let next = deletions.canceled_round("Next").await;
    let next = deletions.delete(&next).await;
    assert_eq!(deletions.finish(next).await, ("succeeded".into(), None));
}
