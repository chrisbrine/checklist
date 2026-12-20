//! CL-784 regression: the reclaim turn settled an upload commit drive 300 s after it
//! started, even while that drive was still copying and reading back in Garage. A live
//! drive now renews its stamp, so reclaim settles only the drive that stopped.

use crate::fixture::Env;
use checklist_object_operations::versions::Kind;
use checklist_store_admission::renew_upload_drive;
use checklist_store_runtime::base::fixture;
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
