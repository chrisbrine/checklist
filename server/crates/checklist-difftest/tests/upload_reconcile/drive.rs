//! CL-784 regression: the reclaim turn settled an upload commit drive 300 s after it
//! started, even while that drive was still copying and reading back in Garage. A live
//! drive now renews its stamp, so reclaim settles only the drive that stopped.

use crate::fixture::Env;
use checklist_object_operations::versions::Kind;
use checklist_store_admission::renew_upload_drive;
use checklist_store_runtime::base::fixture;
use sqlx::{PgPool, postgres::PgPoolOptions};
use std::time::Duration;
use uuid::Uuid;

async fn operation_state(env: &Env, operation: Uuid) -> (String, Option<String>) {
    let sql = "SELECT state,interruption_code FROM checklist.operations WHERE id=$1";
    sqlx::query_as(sql)
        .bind(operation)
        .fetch_one(env.pool())
        .await
        .unwrap()
}

/// Reclaim settles only the stopped drive; the live one keeps running.
async fn reclaims_only_the_stopped_drive(env: &Env, live: Uuid, stopped: Uuid) {
    let admission = fixture::admission(&env.fixture.store);
    assert_eq!(admission.reclaim_request_operations().await.unwrap(), 1);
    assert_eq!(operation_state(env, live).await, ("running".into(), None));
    let interrupted = ("failed".into(), Some("OPERATION_INTERRUPTED".into()));
    assert_eq!(operation_state(env, stopped).await, interrupted);
}

pub(crate) async fn a_live_drive_outlasts_the_reclaim_grace() {
    let env = Env::new().await;
    let ticket = env.ticket().await;
    let live = env
        .staged(&ticket, Kind::Attachment, b"still copying")
        .await;
    let stopped = env
        .staged(&ticket, Kind::Attachment, b"request dropped")
        .await;
    env.claim(&live).await;
    env.claim(&stopped).await;
    // Both drives started six minutes ago; the reclaim grace is five.
    let live_op = env.running(&live, "6 minutes").await;
    let stopped_op = env.running(&stopped, "6 minutes").await;

    // The live drive's Garage work is still running and renews its stamp meanwhile.
    let copy = tokio::time::sleep(Duration::from_millis(400));
    renew_upload_drive(env.pool(), live_op, Duration::from_millis(100), copy).await;
    reclaims_only_the_stopped_drive(&env, live_op, stopped_op).await;
}

async fn stamped_at(db: &PgPool, operation: Uuid) -> String {
    let sql = "SELECT available_at::text FROM checklist.worker_jobs
               WHERE kind='operation' AND target_id=$1";
    let query = sqlx::query_scalar(sql).bind(operation.to_string());
    query.fetch_one(db).await.unwrap()
}

/// One connection renews and reads, so a stamp the drop cut off mid-send runs before the
/// first read instead of at some later checkout.
async fn single_connection(env: &Env) -> PgPool {
    let options = env.pool().connect_options().as_ref().clone();
    let pool = PgPoolOptions::new().max_connections(1);
    pool.connect_with(options).await.unwrap()
}

/// Renew a drive whose storage work never ends, then drop it as a cancelled request does.
async fn renew_until_dropped(db: &PgPool, operation: Uuid) {
    let work = std::future::pending::<()>();
    let every = Duration::from_millis(50);
    let renewing = renew_upload_drive(db, operation, every, work);
    let cancelled = tokio::time::timeout(Duration::from_millis(300), renewing).await;
    assert!(
        cancelled.is_err(),
        "the request dropped the unfinished work"
    );
}

/// Review advice: a cancelled request drops its renewal with its work, so the stamps stop
/// and the reclaim turn can settle that drive once the grace passes.
pub(crate) async fn a_dropped_drive_stops_renewing() {
    let env = Env::new().await;
    let ticket = env.ticket().await;
    let upload = env
        .staged(&ticket, Kind::Attachment, b"request cancelled")
        .await;
    env.claim(&upload).await;
    let operation = env.running(&upload, "6 minutes").await;
    let db = single_connection(&env).await;
    let started = stamped_at(&db, operation).await;

    renew_until_dropped(&db, operation).await;
    let last = stamped_at(&db, operation).await;
    assert_ne!(last, started, "the drive renewed while it ran");
    tokio::time::sleep(Duration::from_millis(400)).await;
    let after = stamped_at(&db, operation).await;
    assert_eq!(after, last, "no stamp in eight intervals after the drop");
    db.close().await;
}
