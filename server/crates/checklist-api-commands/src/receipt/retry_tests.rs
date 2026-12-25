use super::super::*;
use super::{
    AsyncPoolRelease, COMMAND_ID, SerializationFailure, TEST_TIMEOUT, WAIT_DURATION,
    preview_receipt, queued_receipt,
};
use checklist_api_registry_core::ReceiptWaitState;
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
    let (duration, transport) = (Duration::from_secs(45), ReceiptWaitDeadline::default());
    let (_tx, wakes) = watch::channel(());
    let wait = run_stalled_hydration(&transport, wakes, duration);
    let probe = async {
        sleep(Duration::from_secs(16)).await;
        let state = transport.transport_state();
        assert!(matches!(state, ReceiptWaitState::Waiting));
    };
    let (reply, ()) = tokio::join!(wait, probe);
    assert!(matches!(
        reply,
        Err(AuthError::Store(Error::Database(None)))
    ));
    let state = transport.transport_state();
    assert!(matches!(state, ReceiptWaitState::Finished(_)));
}

async fn run_stalled_hydration(
    transport: &ReceiptWaitDeadline,
    wakes: watch::Receiver<()>,
    duration: Duration,
) -> Result<WaitedReceipt, AuthError> {
    let protection = ReceiptWaitProtection::new(Some(duration), Some(transport));
    let observe = || async {
        protection.authorize();
        sleep(duration + Duration::from_secs(1)).await;
        Ok(preview_receipt())
    };
    wait_for_receipt(observe, wakes, Some(duration)).await
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_deadline_withholds_receipt_after_revocation() {
    check_revoked_wait().await;
}

async fn check_revoked_wait() {
    let (calls, authorized, pending_done) = (Cell::new(0), Cell::new(true), Notify::new());
    let (_tx, wakes) = watch::channel(());
    let observe = || async {
        calls.set(calls.get() + 1);
        if authorized.get() {
            pending_done.notify_one();
            return Ok(queued_receipt(1));
        }
        Err(Error::receipt_unavailable(COMMAND_ID, Error::Unauthorized).into())
    };
    let revoke = async {
        pending_done.notified().await;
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

#[tokio::test(start_paused = true)]
async fn receipt_wait_allows_delayed_slot_release_after_a_transient_error() {
    check_delayed_slot_release().await;
}

async fn check_delayed_slot_release() {
    let (pool, calls, started) = (Arc::new(Semaphore::new(2)), Cell::new(0), Instant::now());
    let (_tx, wakes) = watch::channel(());
    let observe = || async {
        calls.set(calls.get() + 1);
        let permit = pool.clone().try_acquire_owned().unwrap();
        if calls.get() == 1 {
            let _rollback = AsyncPoolRelease(Some(permit));
            return Err(sqlx::Error::Database(Box::new(SerializationFailure)).into());
        }
        assert_eq!(calls.get(), 2, "unexpected additional receipt read");
        assert_eq!(pool.available_permits(), 1, "retry overlapped slot release");
        assert!(
            (Duration::from_millis(250)..=Duration::from_millis(251)).contains(&started.elapsed())
        );
        Ok(preview_receipt())
    };
    let reply = wait_for_receipt(observe, wakes, Some(WAIT_DURATION))
        .await
        .unwrap();
    assert_eq!(
        (reply.2, calls.get(), pool.available_permits()),
        (Some(true), 2, 2)
    );
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_withholds_prior_revision_when_revocation_precedes_transient_error() {
    check_revoked_transient().await;
}

async fn check_revoked_transient() {
    let (calls, revision, authorized) = (Cell::new(0), Cell::new(1), Cell::new(true));
    let (first_read, later_lookup) = (Notify::new(), Notify::new());
    let transient_at = Instant::now() + WAIT_DURATION - Duration::from_millis(60);
    let (notify, wakes) = watch::channel(());
    let observe = || async {
        calls.set(calls.get() + 1);
        if revision.get() == 1 {
            assert!(authorized.get());
            first_read.notify_one();
            return Ok(queued_receipt(1));
        }
        assert_eq!(revision.get(), 2);
        later_lookup.notify_one();
        sleep_until(transient_at).await;
        assert!(!authorized.get());
        let failure = sqlx::Error::Database(Box::new(SerializationFailure));
        Err(Error::receipt_unavailable(COMMAND_ID, failure.into()).into())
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
    assert_eq!((calls.get(), Instant::now()), (2, transient_at));
    assert!(matches!(
        reply,
        Err(AuthError::Store(Error::Database(None)))
    ));
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_refuses_without_pending_when_retry_delay_does_not_fit() {
    let calls = Cell::new(0);
    let transient_at = Instant::now() + WAIT_DURATION - Duration::from_millis(60);
    let (_tx, wakes) = watch::channel(());
    let observe = || async {
        calls.set(calls.get() + 1);
        sleep_until(transient_at).await;
        Err(sqlx::Error::Database(Box::new(SerializationFailure)).into())
    };
    let error = wait_for_receipt(observe, wakes, Some(WAIT_DURATION))
        .await
        .unwrap_err();
    assert_eq!(
        (calls.get(), Instant::now(), error.code()),
        (1, transient_at, "STORE_UNAVAILABLE")
    );
    assert!(matches!(error, AuthError::Store(Error::Database(None))));
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_skips_second_database_step_at_fractional_expiry() {
    let duration = Duration::from_micros(750_500);
    for delay in [Duration::from_millis(1), Duration::ZERO] {
        check_fractional_expiry(duration, delay).await;
    }
}

async fn check_fractional_expiry(duration: Duration, delay: Duration) {
    let (steps, resume) = (Cell::new(0), Notify::new());
    let (_tx, wakes) = watch::channel(());
    let observe = || async {
        steps.set(steps.get() + 1);
        resume.notified().await;
        steps.set(steps.get() + 1);
        Ok(preview_receipt())
    };
    let mut wait = pin!(wait_for_receipt(observe, wakes, Some(duration)));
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
