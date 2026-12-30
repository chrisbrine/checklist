//! CL-702: an Epic deletion attempt whose proof budget a held reference fence
//! spends repeats the whole proof; deletion fails closed only after every attempt.
use super::Server;
use serde_json::{Value, json};
use std::{
    cell::Cell,
    time::{Duration, Instant},
};

const FENCE_WAITS: &str = "SELECT pid, query_start::text FROM pg_stat_activity
    WHERE datname=current_database() AND $1=ANY(pg_blocking_pids(pid))
      AND query LIKE '%epic_reference_fence%FOR UPDATE%'";

#[checklist_test_pg::pg_test]
async fn epic_delete_repeats_a_proof_whose_budget_was_spent() {
    let server = Server::start().await;
    let project = server
        .invoke(
            "project_create",
            &json!({"name":"Budget","key_prefix":"BU"}),
        )
        .await;
    let project = project["data"]["id"].as_str().unwrap();
    let held = epic(&server, project, "Held").await;
    let start = Instant::now();
    let refused = delete_behind_writer(&server, project, &held, false).await;
    assert_eq!(
        refused["error"]["code"], "EPIC_HISTORY_UNPROVEN",
        "{refused}"
    );
    // Each of the three attempts waits out its 250 ms lock timeout on the fence.
    assert!(start.elapsed() >= Duration::from_millis(750));
    let kept: (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM checklist.epics WHERE id=$1),
                (SELECT count(*) FROM checklist.events WHERE entity_id=$1)",
    )
    .bind(&held)
    .fetch_one(&server.fixture.pool)
    .await
    .unwrap();
    assert_eq!(kept, (1, 1), "a spent proof keeps the Epic and its history");
    let freed = epic(&server, project, "Freed").await;
    let deleted = delete_behind_writer(&server, project, &freed, true).await;
    assert_eq!(deleted["data"]["deleted"], true, "{deleted}");
}

async fn epic(server: &Server, project: &str, name: &str) -> String {
    let epic = server
        .invoke("epic_create", &json!({"project_id":project,"name":name}))
        .await;
    epic["data"]["id"].as_str().unwrap().to_owned()
}

/// Deletes behind a writer that holds the reference fence. With `release` the
/// writer commits once the first attempt has stopped waiting, which only its
/// lock timeout can end while the fence is held.
async fn delete_behind_writer(server: &Server, project: &str, epic: &str, release: bool) -> Value {
    let pool = &server.fixture.pool;
    let mut writer = pool.begin().await.unwrap();
    let writer_pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
    )
    .fetch_one(&mut *writer)
    .await
    .unwrap();
    let done = &Cell::new(false);
    let args = json!({"project_id":project,"epic_id":epic,"expected_revision":1});
    let deletion = async {
        let reply = server.invoke("epic_delete", &args).await;
        done.set(true);
        reply
    };
    let watch = async move {
        let mut first = None;
        while !done.get() && !first_wait_ended(pool, writer_pid, release, &mut first).await {
            tokio::time::sleep(Duration::from_millis(3)).await;
        }
        writer.commit().await.unwrap();
    };
    tokio::join!(deletion, watch).0
}

/// Remembers the first attempt waiting on the writer; with `release`, reports once
/// that wait is gone.
async fn first_wait_ended(
    pool: &sqlx::PgPool,
    writer_pid: i32,
    release: bool,
    first: &mut Option<(i32, String)>,
) -> bool {
    let waits: Vec<(i32, String)> = sqlx::query_as(FENCE_WAITS)
        .bind(writer_pid)
        .fetch_all(pool)
        .await
        .unwrap();
    let ended = first.as_ref().is_some_and(|wait| !waits.contains(wait));
    *first = first.take().or_else(|| waits.into_iter().next());
    release && ended
}
