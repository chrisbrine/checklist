//! CL-784: settle uploads whose commit drive was interrupted, without their issuer, on the
//! gate's disposable PostgreSQL 19 and Garage. All projects, tickets and bytes are fixtures.

#[path = "upload_reconcile/admission.rs"]
mod admission;
#[path = "upload_reconcile/budget.rs"]
mod budget;
#[path = "upload_reconcile/cases.rs"]
mod cases;
#[path = "upload_reconcile/closeout.rs"]
mod closeout;
#[path = "upload_reconcile/drive.rs"]
mod drive;
#[path = "upload_reconcile/fixture.rs"]
mod fixture;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "upload_reconcile/replay.rs"]
mod replay;
#[path = "upload_reconcile/review.rs"]
mod review;

use std::{future::Future, time::Duration};

async fn gate(name: &str, case: impl Future<Output = ()>) {
    if std::env::var_os("CHECKLIST_TEST_S3_ADDR").is_none() {
        eprintln!("{name} skipped: run with the disposable PostgreSQL and Garage gate");
        return;
    }
    tokio::time::timeout(Duration::from_secs(60), case)
        .await
        .expect("bounded reconcile case");
}

#[tokio::test]
async fn dispatched_uploads_publish_only_after_exact_read_back() {
    gate(
        "dispatched",
        cases::dispatched_uploads_publish_only_after_exact_read_back(),
    )
    .await;
}

#[tokio::test]
async fn copying_uploads_dispatch_once_or_settle_without_writing() {
    gate(
        "copying",
        cases::copying_uploads_dispatch_once_or_settle_without_writing(),
    )
    .await;
}

#[tokio::test]
async fn lost_issuer_and_live_replays() {
    gate("lost_issuer", cases::lost_issuer_and_live_replays()).await;
}

#[tokio::test]
async fn closeout_lists_unsettled_uploads_with_their_route() {
    gate(
        "closeout",
        closeout::closeout_lists_unsettled_uploads_with_their_route(),
    )
    .await;
}

#[tokio::test]
async fn review_reports_settle_without_publishing() {
    gate("review", review::review_reports_settle_without_publishing()).await;
}

#[tokio::test]
async fn a_live_drive_outlasts_the_reclaim_grace() {
    gate(
        "drive_renewal",
        drive::a_live_drive_outlasts_the_reclaim_grace(),
    )
    .await;
}

#[tokio::test]
async fn store_fences_write_nothing_until_lifted() {
    gate(
        "store_fences",
        admission::store_fences_write_nothing_until_lifted(),
    )
    .await;
}

#[tokio::test]
async fn primary_fences_write_nothing_until_lifted() {
    gate(
        "primary_fences",
        admission::primary_fences_write_nothing_until_lifted(),
    )
    .await;
}

#[tokio::test]
async fn a_refused_dispatch_charges_no_bytes() {
    gate("budget", budget::a_refused_dispatch_charges_no_bytes()).await;
}

#[tokio::test]
async fn an_expiry_during_dispatch_reads_nothing() {
    gate(
        "expiry_race",
        budget::an_expiry_during_dispatch_reads_nothing(),
    )
    .await;
}

#[tokio::test]
async fn a_dropped_drive_stops_renewing() {
    gate("drive_drop", drive::a_dropped_drive_stops_renewing()).await;
}

#[tokio::test]
async fn a_full_replay_reads_the_settlement() {
    gate("replay", replay::a_full_replay_reads_the_settlement()).await;
}
