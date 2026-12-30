use super::*;
use checklist_api_registry_core::ReceiptWaitState;
use checklist_store_admission::{Operation, ReceiptBody};
use sqlx::error::{DatabaseError, ErrorKind};
use std::{
    borrow::Cow,
    cell::Cell,
    error::Error as StdError,
    fmt,
    future::Future,
    pin::pin,
    sync::Arc,
    task::{Context, Poll, Waker},
};
use tokio::{
    sync::{Notify, OwnedSemaphorePermit, Semaphore, watch},
    time::{Instant, advance, sleep, sleep_until, timeout},
};

pub(super) const WAIT_DURATION: Duration = Duration::from_millis(750);
pub(super) const TEST_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const COMMAND_ID: &str = "queued-command";

#[path = "retry_tests.rs"]
mod retry_tests;
#[path = "wire_contract.rs"]
mod wire_contract;
use wire_contract::queued_receipt;

pub(super) fn queued(revision: i64) -> BoundReceipt {
    queued_receipt(revision)
}

fn assert_pending_rev2((receipt, _, finished, reason): WaitedReceipt) {
    let (_, reply) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(reply["data"]["revision"], 2);
    assert_eq!(reply["wait"]["finished"], false);
}

pub(super) fn preview_receipt() -> BoundReceipt {
    let (mut receipt, raw, reason) = queued_receipt(2);
    let ReceiptOutcome::Operation(operation) = &mut receipt.outcome else {
        unreachable!("test operation")
    };
    operation.state = OperationState::Succeeded(ReceiptBody::Inline(json!({"state":"preview"})));
    (receipt, raw, reason)
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_returns_pending_when_cutoff_and_deadline_share_a_tick() {
    advance(Duration::from_micros(600)).await;
    let duration = Duration::from_millis(5);
    let deadline = Instant::now() + duration;
    let calls = Cell::new(0);
    let (_tx, wakes) = watch::channel(());
    let observe = || async {
        calls.set(calls.get() + 1);
        sleep(Duration::from_millis(1)).await;
        assert!(Instant::now() < deadline);
        Ok(queued_receipt(2))
    };
    let reply = wait_for_receipt(observe, wakes, Some(duration))
        .await
        .unwrap();
    assert_eq!(calls.get(), 1);
    assert_pending_rev2(reply);
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_keeps_pending_at_the_wake_margin_cutoff() {
    assert_immediate_pending(wait::RECEIPT_WAKE_MARGIN).await;
    assert_immediate_pending(wait::RECEIPT_WAKE_MARGIN + Duration::from_micros(500)).await;
    advance(Duration::from_micros(100)).await;
    assert_immediate_pending(wait::RECEIPT_WAKE_MARGIN + Duration::from_micros(750)).await;
}

async fn count_queued(calls: &Cell<usize>) -> Result<super::BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    Ok(queued_receipt(2))
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_replies_before_a_delayed_wake_within_margin() {
    let duration = wait::RECEIPT_WAKE_MARGIN + Duration::from_millis(4);
    let calls = Cell::new(0);
    let (_tx, wakes) = watch::channel(());
    let mut wait = pin!(wait_for_receipt(
        || count_queued(&calls),
        wakes,
        Some(duration)
    ));
    let first_poll = wait.as_mut().poll(&mut Context::from_waker(Waker::noop()));
    advance(duration + Duration::from_millis(1)).await;
    let Poll::Ready(reply) = first_poll else {
        let late_reply = wait.await;
        panic!("pending read did not reply before the delayed wake: {late_reply:?}");
    };
    assert_eq!(calls.get(), 1);
    assert_pending_rev2(reply.unwrap());
}

async fn assert_immediate_pending(duration: Duration) {
    let started = Instant::now();
    let calls = Cell::new(0);
    let (_tx, wakes) = watch::channel(());
    let result = wait_for_receipt(|| count_queued(&calls), wakes, Some(duration)).await;
    assert_eq!(
        Instant::now(),
        started,
        "wait slept after the last pending read"
    );
    assert_eq!(calls.get(), 1);
    assert_pending_rev2(result.unwrap());
}

async fn observe_pool_slot(
    pool: &Arc<Semaphore>,
    peak: &Cell<usize>,
) -> Result<BoundReceipt, AuthError> {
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
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_never_overlaps_a_connection_with_async_release() {
    let pool = Arc::new(Semaphore::new(2));
    let peak = Cell::new(0);
    let (_tx, wakes) = watch::channel(());
    let reply = wait_for_receipt(
        || observe_pool_slot(&pool, &peak),
        wakes,
        Some(WAIT_DURATION),
    )
    .await;
    sleep(Duration::from_millis(100)).await;
    assert_eq!(pool.available_permits(), 2);
    assert_eq!(peak.get(), 1, "a replacement read overlapped pool cleanup");
    assert_eq!(reply.unwrap().2, Some(true));
}

pub(super) struct AsyncPoolRelease(pub(super) Option<OwnedSemaphorePermit>);

fn spawn_delayed_permit_release(permit: OwnedSemaphorePermit) {
    tokio::spawn(async move {
        sleep(Duration::from_millis(75)).await;
        drop(permit);
    });
}

impl Drop for AsyncPoolRelease {
    fn drop(&mut self) {
        if let Some(permit) = self.0.take() {
            spawn_delayed_permit_release(permit);
        }
    }
}

async fn observe_late_intake(
    calls: &Cell<usize>,
    completion: Instant,
) -> Result<BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    sleep(Duration::from_millis(25)).await;
    if Instant::now() + wait::RECEIPT_FALLBACK_INTERVAL < completion {
        Ok(queued_receipt(1))
    } else {
        sleep_until(completion).await;
        Ok(preview_receipt())
    }
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_observes_intake_completed_late_in_the_wait() {
    let duration = Duration::from_secs(5);
    let completion = Instant::now() + duration - Duration::from_millis(75);
    let (_tx, wakes) = watch::channel(());
    let calls = Cell::new(0);
    let reply = wait_for_receipt(
        || observe_late_intake(&calls, completion),
        wakes,
        Some(duration),
    )
    .await
    .unwrap();
    assert_preview_finished(reply);
    assert!(
        calls.get() <= 4,
        "expected bounded fallback checks, got {}",
        calls.get()
    );
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_gives_fractional_waits_time_to_finish() {
    let duration = Duration::from_millis(80);
    let completion = Instant::now() + Duration::from_millis(65);
    let (_tx, wakes) = watch::channel(());
    let observe = || async {
        sleep_until(completion).await;
        Ok(preview_receipt())
    };
    let reply = wait_for_receipt(observe, wakes, Some(duration))
        .await
        .unwrap();
    assert_preview_finished(reply);
}

fn assert_preview_finished((receipt, _, finished, reason): WaitedReceipt) {
    let (_, reply) = wire_receipt(receipt, false, finished, reason);
    assert_eq!(reply["data"]["state"], "preview");
    assert_eq!(reply["wait"]["finished"], true);
}

async fn observe_former_cutoff(
    calls: &Cell<usize>,
    former_cutoff: Instant,
) -> Result<BoundReceipt, AuthError> {
    calls.set(calls.get() + 1);
    if calls.get() == 1 {
        sleep_until(former_cutoff).await;
        Ok(preview_receipt())
    } else {
        Ok(queued_receipt(1))
    }
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_keeps_the_terminal_result_at_the_former_cutoff() {
    let former_cutoff = Instant::now() + WAIT_DURATION - Duration::from_millis(50);
    let calls = Cell::new(0);
    let (_tx, wakes) = watch::channel(());
    let (_, _, finished, _) = wait_for_receipt(
        || observe_former_cutoff(&calls, former_cutoff),
        wakes,
        Some(WAIT_DURATION),
    )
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
        let (_tx, wakes) = watch::channel(());
        let observe = || observe_late(&calls, late_call, &finished);
        let result = wait_for_receipt(observe, wakes, Some(WAIT_DURATION)).await;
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

async fn observe_pending_before_revocation(
    calls: &Cell<usize>,
    authorized: &Cell<bool>,
    read_at: Instant,
    read_finished: &Notify,
) -> Result<BoundReceipt, AuthError> {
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
}

#[tokio::test(start_paused = true)]
async fn receipt_wait_replies_from_pending_read_before_later_revocation() {
    let deadline = Instant::now() + WAIT_DURATION;
    let read_at = deadline - Duration::from_millis(40);
    let calls = Cell::new(0);
    let authorized = Cell::new(true);
    let read_finished = Notify::new();
    let (_tx, wakes) = watch::channel(());
    let wait = wait_for_receipt(
        || observe_pending_before_revocation(&calls, &authorized, read_at, &read_finished),
        wakes,
        Some(WAIT_DURATION),
    );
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
    let (_tx, wakes) = watch::channel(());
    let reply = timeout(TEST_TIMEOUT, async {
        let _wait = wait_slots.try_acquire().unwrap();
        let protection = ReceiptWaitProtection::new(Some(WAIT_DURATION), Some(&transport));
        let observe = || observe_then_stall(&calls, &transport, &protection, &observation_slots);
        wait_for_receipt(observe, wakes, Some(WAIT_DURATION)).await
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

#[derive(Debug)]
pub(super) struct SerializationFailure;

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
