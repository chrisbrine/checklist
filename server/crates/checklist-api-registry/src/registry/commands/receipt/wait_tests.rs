use super::tests::{TEST_TIMEOUT, preview_receipt, queued as queued_receipt};
use super::*;
use crate::registry::ReceiptWaitState;
use std::{
    cell::Cell,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Instant as StdInstant,
};
use tokio::{
    sync::{Notify, watch},
    time::{Instant, sleep, timeout},
};

#[tokio::test]
async fn receipt_wait_wakes_within_50ms_on_completion_signal() {
    let (notify, wakes) = watch::channel(());
    let completed = Arc::new(AtomicBool::new(false));
    let calls = Arc::new(AtomicU32::new(0));
    let first_read = Arc::new(Notify::new());
    let wait = tokio::spawn(run_wake_wait(
        wakes,
        completed.clone(),
        calls.clone(),
        first_read.clone(),
    ));
    first_read.notified().await;
    sleep(Duration::from_millis(15)).await;
    let signaled_at = StdInstant::now();
    completed.store(true, Ordering::SeqCst);
    notify.send_replace(());
    let (_, _, finished, _) = timeout(TEST_TIMEOUT, wait)
        .await
        .expect("wake must finish promptly")
        .unwrap()
        .unwrap();
    let wake_latency = signaled_at.elapsed();
    assert_eq!(finished, Some(true));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(
        wake_latency < Duration::from_millis(50),
        "wake latency {wake_latency:?} exceeded 50ms budget"
    );
}

async fn run_wake_wait(
    wakes: watch::Receiver<()>,
    completed: Arc<AtomicBool>,
    calls: Arc<AtomicU32>,
    first_read: Arc<Notify>,
) -> Result<WaitedReceipt, AuthError> {
    wait_for_receipt(
        || observe_wake_signal(&completed, &calls, &first_read),
        wakes,
        Some(Duration::from_secs(5)),
    )
    .await
}

async fn observe_wake_signal(
    completed: &AtomicBool,
    calls: &AtomicU32,
    first_read: &Notify,
) -> Result<BoundReceipt, AuthError> {
    if calls.fetch_add(1, Ordering::SeqCst) == 0 {
        first_read.notify_one();
    }
    if completed.load(Ordering::SeqCst) {
        Ok(preview_receipt())
    } else {
        Ok(queued_receipt(1))
    }
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_does_not_lose_wake_sent_during_in_flight_read() {
    let (notify, wakes) = watch::channel(());
    let calls = Cell::new(0);
    let completed = Cell::new(false);
    let read_started = Notify::new();
    let release_read = Notify::new();
    let started = Instant::now();
    let observe = || observe_raced_read(&calls, &completed, &read_started, &release_read);
    let race = async {
        read_started.notified().await;
        completed.set(true);
        notify.send_replace(());
        release_read.notify_one();
    };
    let (reply, ()) = tokio::join!(
        wait_for_receipt(observe, wakes, Some(Duration::from_secs(5))),
        race
    );
    assert_eq!(reply.unwrap().2, Some(true));
    assert_eq!(calls.get(), 2);
    assert_eq!(
        Instant::now(),
        started,
        "lost wake fell back to timer instead of waking immediately"
    );
}

async fn observe_raced_read(
    calls: &Cell<usize>,
    completed: &Cell<bool>,
    read_started: &Notify,
    release_read: &Notify,
) -> Result<BoundReceipt, AuthError> {
    let count = calls.get() + 1;
    calls.set(count);
    if count == 1 {
        read_started.notify_one();
        release_read.notified().await;
        return Ok(queued_receipt(1));
    }
    assert!(completed.get());
    Ok(preview_receipt())
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_uses_bounded_fallback_without_busy_polling_or_closed_sender_spin() {
    for drop_sender in [false, true] {
        check_bounded_fallback(drop_sender).await;
    }
}

async fn check_bounded_fallback(drop_sender: bool) {
    let (notify, wakes) = watch::channel(());
    let _keep = (!drop_sender).then_some(notify);
    let calls = Cell::new(0);
    let started = Instant::now();
    let duration = Duration::from_secs(5);
    let (_, _, finished, _) = wait_for_receipt(|| count_queued(&calls), wakes, Some(duration))
        .await
        .unwrap();
    assert_eq!(finished, Some(false));
    assert_eq!(
        calls.get(),
        4,
        "drop_sender={drop_sender} ran unexpected check count"
    );
    assert!(started.elapsed() < duration);
}

async fn count_queued(calls: &Cell<usize>) -> Result<BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    Ok(queued_receipt(1))
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_cancellation_releases_transport_state_immediately() {
    let (_notify, wakes) = watch::channel(());
    let transport = ReceiptWaitDeadline::default();
    let first_read = Notify::new();
    let protection = ReceiptWaitProtection::new(Some(Duration::from_secs(45)), Some(&transport));
    run_cancelled_wait(&protection, &first_read, wakes).await;
    assert!(matches!(
        transport.transport_state(),
        ReceiptWaitState::Waiting
    ));
    drop(protection);
    assert!(matches!(
        transport.transport_state(),
        ReceiptWaitState::Finished(_)
    ));
}

async fn run_cancelled_wait(
    protection: &ReceiptWaitProtection<'_>,
    first_read: &Notify,
    wakes: watch::Receiver<()>,
) {
    let mut wait = std::pin::pin!(wait_for_receipt(
        || authorize_and_queue(protection, first_read),
        wakes,
        Some(Duration::from_secs(45)),
    ));
    tokio::select! {
        _ = &mut wait => panic!("wait should stay parked on wakes"),
        _ = first_read.notified() => {}
    }
}

async fn authorize_and_queue(
    protection: &ReceiptWaitProtection<'_>,
    first_read: &Notify,
) -> Result<BoundReceipt, AuthError> {
    protection.authorize();
    first_read.notify_one();
    Ok(queued_receipt(1))
}
