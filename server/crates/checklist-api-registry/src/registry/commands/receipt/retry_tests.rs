use super::super::*;
use super::{
    AsyncPoolRelease, COMMAND_ID, SerializationFailure, TEST_TIMEOUT, WAIT_DURATION,
    preview_receipt, queued_receipt,
};
use crate::registry::ReceiptWaitState;
use std::{
    cell::Cell,
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Waker},
};
use tokio::{
    sync::{Notify, Semaphore, watch},
    time::{Instant, advance, sleep, sleep_until, timeout},
};

#[tokio::test(start_paused = true)]
async fn receipt_wait_protects_the_socket_while_the_first_authorized_read_is_hydrating() {
    let duration = Duration::from_secs(45);
    let transport = ReceiptWaitDeadline::default();
    let (_tx, wakes) = watch::channel(());
    let wait = run_stalled_hydration(&transport, wakes, duration);
    let probe = async {
        sleep(Duration::from_secs(16)).await;
        assert!(matches!(
            transport.transport_state(),
            ReceiptWaitState::Waiting
        ));
    };
    let (reply, ()) = tokio::join!(wait, probe);
    assert!(matches!(
        reply,
        Err(AuthError::Store(Error::Database(None)))
    ));
    assert!(matches!(
        transport.transport_state(),
        ReceiptWaitState::Finished(_)
    ));
}

async fn run_stalled_hydration(
    transport: &ReceiptWaitDeadline,
    wakes: watch::Receiver<()>,
    duration: Duration,
) -> Result<WaitedReceipt, AuthError> {
    let protection = ReceiptWaitProtection::new(Some(duration), Some(transport));
    wait_for_receipt(
        || observe_stalled_hydration(&protection, duration),
        wakes,
        Some(duration),
    )
    .await
}

async fn observe_stalled_hydration(
    protection: &ReceiptWaitProtection<'_>,
    duration: Duration,
) -> Result<BoundReceipt, AuthError> {
    protection.authorize();
    sleep(duration + Duration::from_secs(1)).await;
    Ok(preview_receipt())
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_deadline_withholds_receipt_after_revocation() {
    let calls = Cell::new(0);
    let authorized = Cell::new(true);
    let pending_read_finished = Notify::new();
    let (_tx, wakes) = watch::channel(());
    let observe = || observe_revoked_wait(&calls, &authorized, &pending_read_finished);
    let revoke = async {
        pending_read_finished.notified().await;
        authorized.set(false);
    };
    let wait = wait_for_receipt(observe, wakes, Some(WAIT_DURATION));
    let (reply, ()) = timeout(TEST_TIMEOUT, async { tokio::join!(wait, revoke) })
        .await
        .expect("wait must finish after the next authority check");
    assert_eq!(calls.get(), 2);
    let error = reply.unwrap_err();
    assert_eq!(error.code(), "RECEIPT_UNAVAILABLE");
    assert!(matches!(
        error,
        AuthError::Store(Error::ReceiptUnavailable { command_id, .. }) if command_id == COMMAND_ID
    ));
}

async fn observe_revoked_wait(
    calls: &Cell<usize>,
    authorized: &Cell<bool>,
    pending_read_finished: &Notify,
) -> Result<BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    if authorized.get() {
        pending_read_finished.notify_one();
        return Ok(queued_receipt(1));
    }
    Err(Error::receipt_unavailable(COMMAND_ID, Error::Unauthorized).into())
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_allows_delayed_slot_release_after_a_transient_error() {
    let pool = Arc::new(Semaphore::new(2));
    let calls = Cell::new(0);
    let started = Instant::now();
    let (_tx, wakes) = watch::channel(());
    let observe = || observe_delayed_slot(&pool, &calls, started);
    let reply = wait_for_receipt(observe, wakes, Some(WAIT_DURATION))
        .await
        .unwrap();
    assert_eq!(reply.2, Some(true));
    assert_eq!(calls.get(), 2);
    assert_eq!(pool.available_permits(), 2);
}

async fn observe_delayed_slot(
    pool: &Arc<Semaphore>,
    calls: &Cell<usize>,
    started: Instant,
) -> Result<BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    let permit = pool.clone().try_acquire_owned().unwrap();
    if calls.get() == 1 {
        let _rollback = AsyncPoolRelease(Some(permit));
        return Err(sqlx::Error::Database(Box::new(SerializationFailure)).into());
    }
    if calls.get() == 2 {
        assert_eq!(pool.available_permits(), 1, "retry overlapped slot release");
        let delay = started.elapsed();
        assert!((Duration::from_millis(250)..=Duration::from_millis(251)).contains(&delay));
        return Ok(preview_receipt());
    }
    panic!("unexpected additional receipt read");
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_withholds_prior_revision_when_revocation_precedes_transient_error() {
    let calls = Cell::new(0);
    let revision = Cell::new(1);
    let authorized = Cell::new(true);
    let first_read = Notify::new();
    let later_lookup = Notify::new();
    let transient_at = Instant::now() + WAIT_DURATION - Duration::from_millis(60);
    let (notify, wakes) = watch::channel(());
    let observe = || {
        observe_revoked_transient(
            &calls,
            &revision,
            &authorized,
            &first_read,
            &later_lookup,
            transient_at,
        )
    };
    let publish_and_revoke = async {
        first_read.notified().await;
        revision.set(2);
        notify.send_replace(());
        later_lookup.notified().await;
        authorized.set(false);
    };
    let wait = wait_for_receipt(observe, wakes, Some(WAIT_DURATION));
    let (reply, ()) = timeout(TEST_TIMEOUT, async {
        tokio::join!(wait, publish_and_revoke)
    })
    .await
    .expect("the second read must reach the revocation and fail");
    assert_eq!(calls.get(), 2);
    assert_eq!(Instant::now(), transient_at);
    assert!(
        matches!(reply, Err(AuthError::Store(Error::Database(None)))),
        "expected STORE_UNAVAILABLE without receipt data: {reply:?}"
    );
}

async fn observe_revoked_transient(
    calls: &Cell<usize>,
    revision: &Cell<i64>,
    authorized: &Cell<bool>,
    first_read: &Notify,
    later_lookup: &Notify,
    transient_at: Instant,
) -> Result<BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    let observed_revision = revision.get();
    if observed_revision == 1 {
        assert!(authorized.get());
        first_read.notify_one();
        return Ok(queued_receipt(observed_revision));
    }
    assert_eq!(observed_revision, 2);
    later_lookup.notify_one();
    sleep_until(transient_at).await;
    assert!(!authorized.get());
    let failure = sqlx::Error::Database(Box::new(SerializationFailure));
    Err(Error::receipt_unavailable(COMMAND_ID, failure.into()).into())
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_refuses_without_pending_when_retry_delay_does_not_fit() {
    let calls = Cell::new(0);
    let transient_at = Instant::now() + WAIT_DURATION - Duration::from_millis(60);
    let (_tx, wakes) = watch::channel(());
    let observe = || {
        calls.set(calls.get() + 1);
        observe_transient_error(transient_at)
    };
    let error = wait_for_receipt(observe, wakes, Some(WAIT_DURATION))
        .await
        .unwrap_err();
    assert_eq!(calls.get(), 1);
    assert_eq!(Instant::now(), transient_at);
    assert_eq!(error.code(), "STORE_UNAVAILABLE");
    assert!(matches!(error, AuthError::Store(Error::Database(None))));
}

async fn observe_transient_error(transient_at: Instant) -> Result<BoundReceipt, AuthError> {
    sleep_until(transient_at).await;
    Err(sqlx::Error::Database(Box::new(SerializationFailure)).into())
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_skips_second_database_step_at_fractional_expiry() {
    let duration = Duration::from_micros(750_500);
    for delay in [Duration::from_millis(1), Duration::ZERO] {
        check_fractional_expiry(duration, delay).await;
    }
}

async fn check_fractional_expiry(duration: Duration, delay: Duration) {
    let steps = Cell::new(0);
    let resume = Notify::new();
    let (_tx, wakes) = watch::channel(());
    let mut wait = pin!(wait_for_receipt(
        || observe_two_steps(&steps, &resume),
        wakes,
        Some(duration),
    ));
    let mut context = Context::from_waker(Waker::noop());
    assert!(wait.as_mut().poll(&mut context).is_pending());
    assert_eq!(steps.get(), 1);

    advance(duration + delay).await;
    resume.notify_one();
    let reply = wait.as_mut().poll(&mut context);
    assert_eq!(steps.get(), 1, "expired read reached its second step");
    assert!(matches!(
        reply,
        Poll::Ready(Err(AuthError::Store(Error::Database(None))))
    ));
}

async fn observe_two_steps(
    steps: &Cell<usize>,
    resume: &Notify,
) -> Result<BoundReceipt, AuthError> {
    steps.set(steps.get() + 1);
    resume.notified().await;
    steps.set(steps.get() + 1);
    Ok(preview_receipt())
}
