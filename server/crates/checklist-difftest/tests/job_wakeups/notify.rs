//! Migration 070235: every committed ready write notifies its job kind once per
//! transaction on the routed channel; claims, renewals, completions, terminal
//! failures and rollbacks stay silent, and the old channels are untouched.

use super::identity_fixture::Fixture;
use super::support::{MS, claim, job, pool};
use checklist_store_admission::queues::JOB_READY_CHANNEL;
use checklist_store_runtime::queues::{FailureDisposition, enqueue_job};
use sqlx::postgres::PgListener;
use std::time::Duration;
use uuid::Uuid;

async fn listener(f: &Fixture) -> PgListener {
    let mut listener = PgListener::connect_with(&pool(f, 1).await).await.unwrap();
    listener
        .listen_all([JOB_READY_CHANNEL, "checklist_jobs", "checklist_changes"])
        .await
        .unwrap();
    listener
}

/// Every notification that arrives within `quiet` of the previous one.
async fn drain(listener: &mut PgListener, quiet: Duration) -> Vec<(String, String)> {
    let mut seen = Vec::new();
    while let Ok(Ok(next)) = tokio::time::timeout(quiet, listener.recv()).await {
        seen.push((next.channel().to_owned(), next.payload().to_owned()));
    }
    seen.sort();
    seen
}

fn ready(kinds: &[&str]) -> Vec<(String, String)> {
    let mut wakes: Vec<_> = kinds
        .iter()
        .map(|kind| (JOB_READY_CHANNEL.to_owned(), (*kind).to_owned()))
        .collect();
    wakes.sort();
    wakes
}

async fn expect_silent(listener: &mut PgListener, why: &str) {
    let wakes = drain(listener, 300 * MS).await;
    assert!(wakes.is_empty(), "{why}: {wakes:?}");
}

async fn expect_ready(listener: &mut PgListener, kinds: &[&str]) {
    assert_eq!(drain(listener, 300 * MS).await, ready(kinds));
}

pub(crate) async fn commits_notify_each_ready_kind_once() {
    let f = Fixture::new().await;
    let mut listener = listener(&f).await;
    let mut tx = f.pool.begin().await.unwrap();
    for kind in ["wake_a", "wake_a", "wake_a", "wake_b", "wake_b"] {
        let target = Uuid::new_v4().to_string();
        enqueue_job(&mut tx, &job(kind, &target)).await.unwrap();
    }
    expect_silent(&mut listener, "nothing before commit").await;
    tx.commit().await.unwrap();
    expect_ready(&mut listener, &["wake_a", "wake_b"]).await;
    rollbacks_stay_silent(&f, &mut listener).await;
}

async fn rollbacks_stay_silent(f: &Fixture, listener: &mut PgListener) {
    let mut tx = f.pool.begin().await.unwrap();
    let target = Uuid::new_v4().to_string();
    enqueue_job(&mut tx, &job("wake_c", &target)).await.unwrap();
    tx.rollback().await.unwrap();
    expect_silent(listener, "a rollback stays silent").await;
}

pub(crate) async fn leases_and_terminal_states_stay_silent() {
    let f = Fixture::new().await;
    super::support::enqueue(&f, "wake_l").await;
    let mut listener = listener(&f).await;
    let mut lease = claim(&f.store, "wake_l").await.expect("ready job");
    f.store.renew_job(&mut lease).await.unwrap();
    f.store.complete_job(&lease).await.unwrap();
    expect_silent(&mut listener, "claims, renewals and completions").await;
    super::support::enqueue(&f, "wake_l").await;
    expect_ready(&mut listener, &["wake_l"]).await;
    terminal_failures_stay_silent(&f, &mut listener).await;
}

async fn terminal_failures_stay_silent(f: &Fixture, listener: &mut PgListener) {
    let lease = claim(&f.store, "wake_l").await.expect("second job");
    f.store
        .fail_job(&lease, "FIXTURE", FailureDisposition::Terminal)
        .await
        .unwrap();
    expect_silent(listener, "a failed job is not ready").await;
}

pub(crate) async fn deferrals_and_retries_notify_their_future_availability() {
    let f = Fixture::new().await;
    super::support::enqueue(&f, "wake_r").await;
    let mut listener = listener(&f).await;
    let lease = claim(&f.store, "wake_r").await.expect("ready job");
    f.store.defer_job(&lease).await.unwrap();
    expect_ready(&mut listener, &["wake_r"]).await;
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=clock_timestamp() WHERE kind='wake_r'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    expect_ready(&mut listener, &["wake_r"]).await;
    safe_retries_notify(&f, &mut listener).await;
}

async fn safe_retries_notify(f: &Fixture, listener: &mut PgListener) {
    let lease = claim(&f.store, "wake_r").await.expect("due again");
    f.store
        .fail_job(&lease, "FIXTURE", FailureDisposition::SafeRetry)
        .await
        .unwrap();
    let wakes = drain(listener, 300 * MS).await;
    let routed = ready(&["wake_r"]);
    assert!(
        wakes.contains(&routed[0]),
        "a safe retry notifies: {wakes:?}"
    );
    let changes = wakes
        .iter()
        .filter(|(channel, _)| channel == "checklist_changes");
    assert_eq!(
        changes.count(),
        0,
        "the routed wake adds nothing to the change channel"
    );
}
