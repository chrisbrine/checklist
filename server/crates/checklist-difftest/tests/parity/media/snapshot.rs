use super::{
    AUTHORING, Assembly, PROJECT, draft_round, failure, id, json_response, owner_data,
    seed_project, send, step,
};
use reqwest::{RequestBuilder, Response, StatusCode};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Transaction};
use std::time::Duration;

pub(super) async fn run() {
    let server = Assembly::start().await;
    let round = prepare_paged_round(&server).await;
    let read = || {
        server.get_query(
            "/v1/queries/media_item_page",
            &server.db.owner,
            &[
                ("project_id", PROJECT),
                ("round_id", id(&round)),
                ("limit", "1"),
            ],
        )
    };
    let (_, control) = json_response(read(), StatusCode::OK).await;
    assert!(
        control["data"]["next_cursor"].is_string(),
        "two-item control must page"
    );
    let (purge, blocker) = lock_removal_fence(&server.db.pool).await;
    let advance = advance_removal_fence(&server.db.pool, purge, blocker);
    let stale = read_during_purge(read(), advance).await;
    failure(stale, &json!("CURSOR_RESET")).await;
    assert_no_stale_snapshot(&server.db.pool, read()).await;
}

async fn read_during_purge(
    request: RequestBuilder,
    advance: impl std::future::Future<Output = ()>,
) -> Response {
    let response = send(request);
    tokio::pin!(response);
    // Race the response headers against the fence. Read the diagnostic body afterward.
    let mut early = None;
    tokio::select! {
        () = advance => (),
        () = async { early = Some(response.as_mut().await); } => (),
    }
    if let Some(reply) = early {
        reject_early_page(reply).await;
    }
    response.await
}

async fn reject_early_page(early: Response) {
    let status = early.status();
    let result: Value = serde_json::from_slice(&early.bytes().await.unwrap()).unwrap();
    panic!(
        "media page finished before the removal fence: {status} {}",
        result["error"]["code"]
    );
}

async fn assert_no_stale_snapshot(pool: &PgPool, fresh_read: RequestBuilder) {
    let saved: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.query_snapshots")
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(saved, 1);
    let (_, fresh) = json_response(fresh_read, StatusCode::OK).await;
    assert!(fresh["data"]["next_cursor"].is_string());
}

async fn prepare_paged_round(server: &Assembly) -> Value {
    seed_project(server).await;
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    let round = draft_round(
        server,
        PROJECT,
        "Snapshot race",
        &step(&authoring, "draft")["params"],
    )
    .await;
    for title in ["First page", "Second page"] {
        owner_data(
            server,
            "media_item_create",
            &json!({"round_id":id(&round),"title":title}),
        )
        .await;
    }
    round
}

async fn lock_removal_fence(pool: &PgPool) -> (Transaction<'static, Postgres>, i32) {
    let mut purge = pool.begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *purge)
        .await
        .unwrap();
    sqlx::query(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR UPDATE",
    )
    .bind(PROJECT)
    .execute(&mut *purge)
    .await
    .unwrap();
    (purge, blocker)
}

async fn advance_removal_fence(pool: &PgPool, mut purge: Transaction<'_, Postgres>, blocker: i32) {
    wait_for_fence_lock(pool, blocker).await;
    sqlx::query("UPDATE checklist.project_removal_fences SET epoch=epoch+1 WHERE project_id=$1")
        .bind(PROJECT)
        .execute(&mut *purge)
        .await
        .unwrap();
    purge.commit().await.unwrap();
}

async fn poll_fence_lock(pool: &PgPool, blocker: i32) {
    loop {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE datname=current_database()
           AND wait_event_type='Lock'
           AND $1=ANY(pg_blocking_pids(pid)))",
        )
        .bind(blocker)
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn wait_for_fence_lock(pool: &PgPool, blocker: i32) {
    tokio::time::timeout(Duration::from_secs(4), poll_fence_lock(pool, blocker))
        .await
        .expect("deferred save waited for the project fence");
}
