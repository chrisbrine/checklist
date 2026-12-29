use super::tests::{TEST_TIMEOUT, preview_receipt, queued as queued_receipt};
use super::*;
use checklist_api_registry_core::ReceiptWaitState;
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
    check_wake_within_50ms().await;
}

async fn check_wake_within_50ms() {
    let (notify, wakes) = watch::channel(());
    let done = Arc::new(AtomicBool::new(false));
    let (calls, first) = (Arc::new(AtomicU32::new(0)), Arc::new(Notify::new()));
    let state = (done.clone(), calls.clone(), first.clone());
    let wait = tokio::spawn(run_wake_wait(wakes, state));
    first.notified().await;
    sleep(Duration::from_millis(15)).await;
    let signaled = StdInstant::now();
    done.store(true, Ordering::SeqCst);
    notify.send_replace(());
    let (_, _, finished, _) = timeout(TEST_TIMEOUT, wait).await.unwrap().unwrap().unwrap();
    assert_eq!(finished, Some(true));
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(signaled.elapsed() < Duration::from_millis(50));
}

async fn run_wake_wait(
    wakes: watch::Receiver<()>,
    (done, calls, first): (Arc<AtomicBool>, Arc<AtomicU32>, Arc<Notify>),
) -> Result<WaitedReceipt, AuthError> {
    let observe = || async {
        if calls.fetch_add(1, Ordering::SeqCst) == 0 {
            first.notify_one();
        }
        Ok(if done.load(Ordering::SeqCst) {
            preview_receipt()
        } else {
            queued_receipt(1)
        })
    };
    wait_for_receipt(observe, wakes, Some(Duration::from_secs(5))).await
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_does_not_lose_wake_sent_during_in_flight_read() {
    check_wake_during_read().await;
}

async fn check_wake_during_read() {
    let (notify, wakes) = watch::channel(());
    let (calls, done, started) = (Cell::new(0), Cell::new(false), Instant::now());
    let (read_started, release) = (Notify::new(), Notify::new());
    let observe = || async {
        let count = calls.get() + 1;
        calls.set(count);
        if count == 1 {
            read_started.notify_one();
            release.notified().await;
            return Ok(queued_receipt(1));
        }
        assert!(done.get());
        Ok(preview_receipt())
    };
    let race = async {
        read_started.notified().await;
        done.set(true);
        notify.send_replace(());
        release.notify_one();
    };
    let (reply, ()) = tokio::join!(
        wait_for_receipt(observe, wakes, Some(Duration::from_secs(5))),
        race
    );
    assert_eq!(
        (reply.unwrap().2, calls.get(), Instant::now()),
        (Some(true), 2, started)
    );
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
    let (calls, started, duration) = (Cell::new(0), Instant::now(), Duration::from_secs(5));
    let observe = || async {
        calls.set(calls.get() + 1);
        Ok(queued_receipt(1))
    };
    let (_, _, finished, _) = wait_for_receipt(observe, wakes, Some(duration))
        .await
        .unwrap();
    assert_eq!(
        (finished, calls.get()),
        (Some(false), 4),
        "drop={drop_sender}"
    );
    assert!(started.elapsed() < duration);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_cancellation_releases_transport_state_immediately() {
    let (_notify, wakes) = watch::channel(());
    let (transport, first) = (ReceiptWaitDeadline::default(), Notify::new());
    let protection = ReceiptWaitProtection::new(Some(Duration::from_secs(45)), Some(&transport));
    run_cancelled_wait(&protection, &first, wakes).await;
    let state = transport.transport_state();
    assert!(matches!(state, ReceiptWaitState::Waiting));
    drop(protection);
    let state = transport.transport_state();
    assert!(matches!(state, ReceiptWaitState::Finished(_)));
}

async fn run_cancelled_wait(
    protection: &ReceiptWaitProtection<'_>,
    first: &Notify,
    wakes: watch::Receiver<()>,
) {
    let observe = || async {
        protection.authorize();
        first.notify_one();
        Ok(queued_receipt(1))
    };
    let dur = Some(Duration::from_secs(45));
    let mut wait = std::pin::pin!(wait_for_receipt(observe, wakes, dur));
    tokio::select! {
        _ = &mut wait => panic!("wait should stay parked on wakes"),
        _ = first.notified() => {}
    }
}

fn running_receipt(revision: i64) -> BoundReceipt {
    let (mut receipt, raw, reason) = queued_receipt(revision);
    let ReceiptOutcome::Operation(op) = &mut receipt.outcome else {
        unreachable!("test operation")
    };
    op.state = OperationState::Running;
    (receipt, raw, reason)
}

fn assert_running_reply((receipt, _, finished, reason): WaitedReceipt, revision: i64) {
    let (status, reply) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["data"]["state"], "running");
    assert_eq!(reply["data"]["revision"], revision);
    assert_eq!(reply["command_outcome"], "accepted");
    assert_eq!(reply["wait"]["finished"], false);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_returns_running_when_final_commit_takes_200ms() {
    for duration in [Duration::from_secs(5), Duration::from_secs(45)] {
        assert_delayed_final_commit(duration).await;
    }
}

async fn assert_delayed_final_commit(duration: Duration) {
    let (_tx, wakes) = watch::channel(());
    let (started, calls, delayed) = (Instant::now(), Cell::new(0_u32), Cell::new(0_u32));
    let deadline = started + duration;
    let observe = || async {
        calls.set(calls.get() + 1);
        let near_end = deadline.saturating_duration_since(Instant::now())
            <= wait::RECEIPT_WAKE_MARGIN + Duration::from_millis(25);
        delayed.set(delayed.get() + u32::from(near_end));
        sleep(Duration::from_millis(if near_end { 220 } else { 5 })).await;
        Ok(running_receipt(2))
    };
    let reply = wait_for_receipt(observe, wakes, Some(duration))
        .await
        .unwrap();
    assert_running_reply(reply, 2);
    assert_eq!(delayed.get(), 1);
    assert!(calls.get() >= 2 && started.elapsed() < duration);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_adapts_margin_when_earlier_commits_are_slow() {
    assert_sustained_slow_commits().await;
}

async fn assert_sustained_slow_commits() {
    let (_tx, wakes) = watch::channel(());
    let (duration, started, calls) = (Duration::from_secs(5), Instant::now(), Cell::new(0_u32));
    let observe = || async {
        let call = calls.get() + 1;
        calls.set(call);
        sleep(Duration::from_millis(if call <= 2 { 400 } else { 650 })).await;
        Ok(running_receipt(i64::from(call)))
    };
    let reply = wait_for_receipt(observe, wakes, Some(duration))
        .await
        .unwrap();
    assert_running_reply(reply, 3);
    assert_eq!(calls.get(), 3);
    assert!(started.elapsed() < duration);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_returns_store_unavailable_when_store_is_unavailable() {
    let duration = Duration::from_secs(5);
    assert_unavailable_after(duration, 0).await;
    assert_unavailable_after(duration, 1).await;
    assert_stalled_final_read(duration).await;
}

async fn assert_unavailable_after(duration: Duration, ok_reads: u32) {
    let (_tx, wakes) = watch::channel(());
    let (started, calls) = (Instant::now(), Cell::new(0_u32));
    let observe = || async {
        let n = calls.get() + 1;
        calls.set(n);
        (n <= ok_reads)
            .then(|| running_receipt(i64::from(n)))
            .ok_or_else(|| Error::Database(None).into())
    };
    let err = wait_for_receipt(observe, wakes, Some(duration))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "STORE_UNAVAILABLE");
    assert_eq!(calls.get(), ok_reads + 1);
    assert!(started.elapsed() < duration);
}

async fn assert_stalled_final_read(duration: Duration) {
    let (_tx, wakes) = watch::channel(());
    let (started, deadline) = (Instant::now(), Instant::now() + duration);
    let observe = || async {
        if deadline.saturating_duration_since(Instant::now()) <= wait::RECEIPT_WAKE_MARGIN {
            sleep(duration).await;
        }
        Ok(running_receipt(1))
    };
    let err = wait_for_receipt(observe, wakes, Some(duration))
        .await
        .unwrap_err();
    assert_eq!(err.code(), "STORE_UNAVAILABLE");
    assert!((duration..=duration + Duration::from_millis(1)).contains(&started.elapsed()));
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_preserves_valid_receipt_observed_at_exact_deadline() {
    use std::{
        future::Future,
        pin::pin,
        task::{Context, Waker},
    };
    let (_tx, wakes) = watch::channel(());
    let duration = Duration::from_secs(5);
    let observe = || async {
        // Advance to the exact deadline during the read poll (observed_at == deadline).
        let mut step = pin!(tokio::time::advance(duration));
        let _ = step.as_mut().poll(&mut Context::from_waker(Waker::noop()));
        Ok(preview_receipt())
    };
    let (_, _, finished, _) = wait_for_receipt(observe, wakes, Some(duration))
        .await
        .expect("valid receipt returned at exact deadline must not be discarded");
    assert_eq!(finished, Some(true));
}
