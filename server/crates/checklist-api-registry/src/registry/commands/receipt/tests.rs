use super::*;
use crate::registry::ReceiptWaitState;
use checklist_store::admission::Operation;
use sqlx::error::{DatabaseError, ErrorKind};
use std::{
    borrow::Cow,
    cell::Cell,
    error::Error as StdError,
    fmt,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Waker},
};
use tokio::{
    sync::{Notify, OwnedSemaphorePermit, Semaphore},
    time::{advance, sleep, timeout},
};

const WAIT_DURATION: Duration = Duration::from_millis(750);
const TEST_TIMEOUT: Duration = Duration::from_secs(2);
const COMMAND_ID: &str = "queued-command";

#[tokio::test(start_paused = true)]
async fn receipt_wait_returns_pending_when_cutoff_and_deadline_share_a_tick() {
    advance(Duration::from_micros(600)).await;
    let duration = Duration::from_millis(5);
    let deadline = Instant::now() + duration;
    let calls = Cell::new(0);
    let observe = || async {
        calls.set(calls.get() + 1);
        sleep(Duration::from_millis(1)).await;
        assert!(Instant::now() < deadline);
        Ok(queued_receipt(2))
    };
    let (receipt, _, finished, reason) = wait_for_receipt(observe, Some(duration)).await.unwrap();
    let (_, reply) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(calls.get(), 1);
    assert_eq!(reply["data"]["revision"], 2);
    assert_eq!(reply["wait"]["finished"], false);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_keeps_pending_with_exactly_one_poll_interval_left() {
    assert_immediate_pending(Duration::from_millis(250)).await;
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_keeps_pending_with_half_a_millisecond_beyond_one_poll() {
    assert_immediate_pending(Duration::from_micros(250_500)).await;
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_keeps_pending_when_next_poll_and_deadline_share_a_tick() {
    advance(Duration::from_micros(100)).await;
    assert_immediate_pending(Duration::from_micros(250_750)).await;
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_replies_with_254_ms_left_before_a_delayed_poll() {
    let duration = Duration::from_millis(254);
    let calls = Cell::new(0);
    let observe = || async {
        calls.set(calls.get() + 1);
        Ok(queued_receipt(2))
    };
    let mut wait = pin!(wait_for_receipt(observe, Some(duration)));
    let first_poll = wait.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    advance(duration + Duration::from_millis(1)).await;
    let Poll::Ready(reply) = first_poll else {
        let late_reply = wait.await;
        panic!("pending read did not reply before the delayed poll: {late_reply:?}");
    };
    let (receipt, _, finished, reason) = reply.unwrap();
    let (_, body) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(calls.get(), 1);
    assert_eq!(body["data"]["revision"], 2);
    assert_eq!(body["wait"]["finished"], false);
}

async fn assert_immediate_pending(duration: Duration) {
    let started = Instant::now();
    let calls = Cell::new(0);
    let observe = || async {
        calls.set(calls.get() + 1);
        Ok(queued_receipt(2))
    };
    let result = wait_for_receipt(observe, Some(duration)).await;
    assert_eq!(
        Instant::now(),
        started,
        "wait slept after the last pending read"
    );
    assert_eq!(calls.get(), 1);
    let (receipt, _, finished, reason) = result.unwrap();
    let (_, reply) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(reply["data"]["revision"], 2);
    assert_eq!(reply["wait"]["finished"], false);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_never_overlaps_a_connection_with_async_release() {
    let pool = Arc::new(Semaphore::new(2));
    let peak = Cell::new(0);
    let observe = || async {
        let permit = pool.clone().try_acquire_owned().unwrap();
        let held = 2 - pool.available_permits();
        peak.set(peak.get().max(held));
        let mut connection = AsyncPoolRelease(Some(permit));
        if held == 1 {
            sleep(Duration::from_millis(725)).await;
        }
        // Completion makes the slot reusable. Dropping an unfinished
        // observation holds it while the simulated rollback drains.
        drop(connection.0.take());
        Ok(preview_receipt())
    };
    let reply = wait_for_receipt(observe, Some(WAIT_DURATION)).await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(pool.available_permits(), 2);
    assert_eq!(peak.get(), 1, "a replacement read overlapped pool cleanup");
    assert_eq!(reply.unwrap().2, Some(true));
}

struct AsyncPoolRelease(Option<OwnedSemaphorePermit>);

impl Drop for AsyncPoolRelease {
    fn drop(&mut self) {
        if let Some(permit) = self.0.take() {
            tokio::spawn(async move {
                sleep(Duration::from_millis(75)).await;
                drop(permit);
            });
        }
    }
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_observes_intake_completed_late_in_the_wait() {
    let duration = Duration::from_secs(5);
    let completion = Instant::now() + duration - Duration::from_millis(75);
    let observe = || async {
        sleep(Duration::from_millis(25)).await;
        if Instant::now() + RECEIPT_POLL_INTERVAL < completion {
            Ok(queued_receipt(1))
        } else {
            sleep_until(completion).await;
            Ok(preview_receipt())
        }
    };
    let (receipt, _, finished, reason) = wait_for_receipt(observe, Some(duration)).await.unwrap();
    let (_, reply) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(reply["data"]["state"], "preview");
    assert_eq!(reply["wait"]["finished"], true);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_gives_fractional_waits_time_to_finish() {
    let duration = Duration::from_millis(80);
    let completion = Instant::now() + Duration::from_millis(65);
    let observe = || async {
        sleep_until(completion).await;
        Ok(preview_receipt())
    };
    let (receipt, _, finished, reason) = wait_for_receipt(observe, Some(duration)).await.unwrap();
    let (_, reply) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(reply["data"]["state"], "preview");
    assert_eq!(reply["wait"]["finished"], true);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_keeps_the_terminal_result_at_the_former_cutoff() {
    let former_cutoff = Instant::now() + WAIT_DURATION - Duration::from_millis(50);
    let calls = Cell::new(0);
    let observe = || async {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            sleep_until(former_cutoff).await;
            Ok(preview_receipt())
        } else {
            Ok(queued_receipt(1))
        }
    };
    let (_, _, finished, _) = wait_for_receipt(observe, Some(WAIT_DURATION))
        .await
        .unwrap();
    assert_eq!(finished, Some(true));
    assert_eq!(calls.get(), 1);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_discards_first_or_later_reads_that_finish_after_deadline() {
    for late_call in [1, 2] {
        let calls = Cell::new(0);
        let finished = Cell::new(false);
        let observe = || observe_late(&calls, late_call, &finished);
        let result = wait_for_receipt(observe, Some(WAIT_DURATION)).await;
        assert_eq!(calls.get(), late_call);
        assert!(
            finished.get(),
            "the fixture completes in the poll that crosses expiry"
        );
        assert!(
            matches!(result, Err(AuthError::Store(Error::Database(None)))),
            "read {late_call} should return STORE_UNAVAILABLE without receipt data: {result:?}",
        );
    }
}

async fn observe_late(
    calls: &Cell<u32>,
    late_call: u32,
    finished: &Cell<bool>,
) -> Result<BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    if calls.get() != late_call {
        return Ok(queued_receipt(1));
    }
    // Cross the exact deadline and finish the read in the same task poll.
    let mut advance = pin!(advance(WAIT_DURATION + Duration::from_millis(1)));
    let _ = advance
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()));
    finished.set(true);
    Ok(preview_receipt())
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_replies_from_pending_read_before_later_revocation() {
    let deadline = Instant::now() + WAIT_DURATION;
    let read_at = deadline - Duration::from_millis(100);
    let calls = Cell::new(0);
    let authorized = Cell::new(true);
    let read_finished = Notify::new();
    let observe = || async {
        calls.set(calls.get() + 1);
        if calls.get() == 1 {
            return Ok(queued_receipt(1));
        }
        sleep_until(read_at).await;
        if !authorized.get() {
            return Err(Error::receipt_unavailable(COMMAND_ID, Error::Unauthorized).into());
        }
        read_finished.notify_one();
        Ok(queued_receipt(2))
    };
    let wait = wait_for_receipt(observe, Some(WAIT_DURATION));
    tokio::pin!(wait);
    // The wait is polled first, so a completed read must return in that same poll.
    let before_revocation = tokio::select! {
        biased;
        _reply = &mut wait => Some(_reply),
        _ = read_finished.notified() => None,
    };
    assert_eq!(calls.get(), 2);
    authorized.set(false);
    sleep_until(deadline).await;
    if before_revocation.is_none() {
        let late_reply = timeout(TEST_TIMEOUT, wait).await.unwrap();
        panic!("pending read held its reply until after revocation: {late_reply:?}");
    }
    assert_eq!(calls.get(), 2);
    let (receipt, _, finished, reason) = before_revocation.unwrap().unwrap();
    let (status, reply) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reply["command_id"], COMMAND_ID);
    assert_eq!(reply["operation_id"], uuid::Uuid::nil().to_string());
    assert_eq!(reply["data"]["state"], "queued");
    assert_eq!(reply["data"]["revision"], 2);
    assert_eq!(reply["wait"]["finished"], false);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_replies_at_deadline_and_releases_its_slot_during_a_stalled_read() {
    let calls = Cell::new(0);
    let wait_slots = Semaphore::new(1);
    let observation_slots = Semaphore::new(1);
    let transport = ReceiptWaitDeadline::default();
    let start = Instant::now();
    let reply = timeout(TEST_TIMEOUT, async {
        let _wait = wait_slots.try_acquire().unwrap();
        let protection = ReceiptWaitProtection::new(Some(WAIT_DURATION), Some(&transport));
        let observe = || observe_then_stall(&calls, &transport, &protection, &observation_slots);
        wait_for_receipt(observe, Some(WAIT_DURATION)).await
    })
    .await
    .expect("receipt wait must finish at the deadline");
    let elapsed = start.elapsed();
    assert!(
        (WAIT_DURATION..=WAIT_DURATION + Duration::from_millis(1)).contains(&elapsed),
        "receipt wait returned at {elapsed:?} for a {WAIT_DURATION:?} deadline"
    );
    assert_eq!(calls.get(), 2);
    assert_eq!(reply.unwrap_err().code(), "STORE_UNAVAILABLE");
    assert!(wait_slots.try_acquire().is_ok());
    assert!(observation_slots.try_acquire().is_ok());
    assert!(matches!(
        transport.transport_state(),
        ReceiptWaitState::Finished(_)
    ));
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_skips_second_database_step_at_fractional_expiry() {
    let duration = Duration::from_micros(750_500);
    for delay in [Duration::from_millis(1), Duration::ZERO] {
        let steps = Cell::new(0);
        let resume = Notify::new();
        let observe = || async {
            steps.set(steps.get() + 1);
            resume.notified().await;
            steps.set(steps.get() + 1);
            Ok(preview_receipt())
        };
        let mut wait = pin!(wait_for_receipt(observe, Some(duration)));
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
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_protects_the_socket_while_the_first_authorized_read_is_hydrating() {
    let duration = Duration::from_secs(45);
    let transport = ReceiptWaitDeadline::default();
    let wait = async {
        let protection = ReceiptWaitProtection::new(Some(duration), Some(&transport));
        let observe = || async {
            protection.authorize();
            sleep(duration + Duration::from_secs(1)).await;
            Ok(preview_receipt())
        };
        wait_for_receipt(observe, Some(duration)).await
    };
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

#[tokio::test(start_paused = true)]
async fn receipt_wait_deadline_withholds_receipt_after_revocation() {
    let calls = Cell::new(0);
    let authorized = Cell::new(true);
    let pending_read_finished = Notify::new();
    let observe = || async {
        calls.set(calls.get() + 1);
        if authorized.get() {
            pending_read_finished.notify_one();
            return Ok(queued_receipt(1));
        }
        Err(Error::receipt_unavailable(COMMAND_ID, Error::Unauthorized).into())
    };
    let revoke = async {
        pending_read_finished.notified().await;
        authorized.set(false);
    };
    let wait = wait_for_receipt(observe, Some(WAIT_DURATION));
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
    let pool = Arc::new(Semaphore::new(2));
    let calls = Cell::new(0);
    let started = Instant::now();
    let observe = || async {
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
    };
    let reply = wait_for_receipt(observe, Some(WAIT_DURATION))
        .await
        .unwrap();
    assert_eq!(reply.2, Some(true));
    assert_eq!(calls.get(), 2);
    assert_eq!(pool.available_permits(), 2);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_withholds_prior_revision_when_revocation_precedes_transient_error() {
    let calls = Cell::new(0);
    let revision = Cell::new(1);
    let authorized = Cell::new(true);
    let first_read = Notify::new();
    let later_lookup = Notify::new();
    let transient_at = Instant::now() + WAIT_DURATION - Duration::from_millis(60);
    let observe = || async {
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
    };
    let publish_and_revoke = async {
        first_read.notified().await;
        revision.set(2);
        later_lookup.notified().await;
        authorized.set(false);
    };
    let wait = wait_for_receipt(observe, Some(WAIT_DURATION));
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

#[tokio::test(start_paused = true)]
async fn receipt_wait_refuses_without_pending_when_retry_delay_does_not_fit() {
    let calls = Cell::new(0);
    let transient_at = Instant::now() + WAIT_DURATION - Duration::from_millis(60);
    let observe = || {
        calls.set(calls.get() + 1);
        observe_transient_error(transient_at)
    };
    let error = wait_for_receipt(observe, Some(WAIT_DURATION))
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

async fn observe_then_stall(
    calls: &Cell<u32>,
    transport: &ReceiptWaitDeadline,
    protection: &ReceiptWaitProtection<'_>,
    observation_slots: &Semaphore,
) -> Result<BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    if calls.get() == 1 {
        protection.authorize();
        return Ok(queued_receipt(1));
    }
    assert!(matches!(
        transport.transport_state(),
        ReceiptWaitState::Waiting
    ));
    let _observation = observation_slots.try_acquire().unwrap();
    sleep(WAIT_DURATION).await;
    Ok(preview_receipt())
}

fn queued_receipt(revision: i64) -> BoundReceipt {
    let receipt = Receipt {
        command_id: COMMAND_ID.into(),
        outcome: ReceiptOutcome::Operation(Operation {
            id: uuid::Uuid::nil(),
            revision,
            state: OperationState::Queued,
            outcome_unknown: false,
            recoverable: false,
        }),
    };
    (receipt, None, None)
}

fn preview_receipt() -> BoundReceipt {
    let (mut receipt, raw, reason) = queued_receipt(2);
    let ReceiptOutcome::Operation(operation) = &mut receipt.outcome else {
        unreachable!("test operation")
    };
    operation.state = OperationState::Succeeded(ReceiptBody::Inline(json!({"state":"preview"})));
    (receipt, raw, reason)
}

#[derive(Debug)]
struct SerializationFailure;

impl fmt::Display for SerializationFailure {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.message())
    }
}

impl StdError for SerializationFailure {}

impl DatabaseError for SerializationFailure {
    fn message(&self) -> &str {
        "receipt fixture serialization failure"
    }

    fn code(&self) -> Option<Cow<'_, str>> {
        Some(Cow::Borrowed("40001"))
    }

    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }

    fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
        self
    }

    fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
        self
    }

    fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
        self
    }
}
