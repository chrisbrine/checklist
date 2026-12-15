use super::{BoundReceipt, WaitedReceipt};
use checklist_store_admission::{OperationState, ReceiptOutcome};
use checklist_store_core::{AuthError, Error};
use std::{
    future::{Future, poll_fn},
    pin::pin,
    task::Poll,
    time::Duration,
};
use tokio::{
    sync::watch,
    time::{Instant, sleep_until, timeout_at},
};

pub(super) const RECEIPT_FALLBACK_INTERVAL: Duration = Duration::from_secs(2);
pub(super) const RECEIPT_RETRY_INTERVAL: Duration = Duration::from_millis(250);
pub(super) const RECEIPT_WAKE_MARGIN: Duration = Duration::from_millis(50);
const RECEIPT_MIN_WAIT: Duration = Duration::from_millis(5);

enum WaitStep {
    Reply(Result<WaitedReceipt, AuthError>),
    WaitUntil(Instant),
    RetryAt(Instant),
    Expired,
}

pub(super) async fn wait_for_receipt<F: Future<Output = Result<BoundReceipt, AuthError>>>(
    mut observe: impl FnMut() -> F,
    wakes: watch::Receiver<()>,
    wait: Option<Duration>,
) -> Result<WaitedReceipt, AuthError> {
    let Some(duration) = wait.filter(|duration| !duration.is_zero()) else {
        return observe().await.map(|r| observed_reply(r, wait.is_some()));
    };
    let deadline = Instant::now() + duration;
    let mut wakes = Some(wakes);
    while Instant::now() < deadline {
        if let Some(rx) = wakes.as_mut() {
            // Capture the wake version before reading PostgreSQL so a commit
            // racing with the read wakes the next select without a lost wake.
            rx.borrow_and_update();
        }
        let result = read_before_deadline(observe(), deadline).await;
        let observed_at = Instant::now();
        if observed_at >= deadline {
            break;
        }
        match next_step(result, observed_at, deadline) {
            WaitStep::Reply(reply) => return reply,
            WaitStep::RetryAt(at) => sleep_until(at).await,
            WaitStep::WaitUntil(at) => wait_until_next_check(&mut wakes, at).await,
            WaitStep::Expired => break,
        }
    }
    Err(Error::Database(None).into())
}

fn next_step(
    result: Result<BoundReceipt, AuthError>,
    observed_at: Instant,
    deadline: Instant,
) -> WaitStep {
    let remaining = deadline.saturating_duration_since(observed_at);
    match result {
        Ok(receipt) => {
            let reply = observed_reply(receipt, true);
            if reply.2 == Some(true) || remaining <= RECEIPT_WAKE_MARGIN + RECEIPT_MIN_WAIT {
                return WaitStep::Reply(Ok(reply));
            }
            let final_check_at = observed_at + (remaining - RECEIPT_WAKE_MARGIN);
            WaitStep::WaitUntil((observed_at + RECEIPT_FALLBACK_INTERVAL).min(final_check_at))
        }
        Err(error) if !retryable_receipt_read(&error) => WaitStep::Reply(Err(error)),
        Err(_) if remaining <= RECEIPT_RETRY_INTERVAL + RECEIPT_WAKE_MARGIN => WaitStep::Expired,
        Err(_) => WaitStep::RetryAt(observed_at + RECEIPT_RETRY_INTERVAL),
    }
}

async fn wait_until_next_check(wakes: &mut Option<watch::Receiver<()>>, fallback_at: Instant) {
    let Some(rx) = wakes.as_mut() else {
        sleep_until(fallback_at).await;
        return;
    };
    if let Ok(Err(_)) = timeout_at(fallback_at, rx.changed()).await {
        *wakes = None;
        sleep_until(fallback_at).await;
    }
}

async fn read_before_deadline<F: Future<Output = Result<BoundReceipt, AuthError>>>(
    read: F,
    deadline: Instant,
) -> Result<BoundReceipt, AuthError> {
    let (mut read, mut timer) = (pin!(read), pin!(sleep_until(deadline)));
    poll_fn(|cx| {
        if Instant::now() >= deadline || timer.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(Error::Database(None).into()));
        }
        read.as_mut().poll(cx)
    })
    .await
}

fn retryable_receipt_read(error: &AuthError) -> bool {
    matches!(error, AuthError::Store(error)
        if matches!(error.sqlstate(), Some("55P03" | "40001" | "40P01")))
}

fn observed_reply((receipt, raw, reason): BoundReceipt, waited: bool) -> WaitedReceipt {
    let pending = matches!(&receipt.outcome, ReceiptOutcome::Operation(operation)
        if matches!(operation.state, OperationState::Queued | OperationState::Running));
    (receipt, raw, waited.then_some(!pending), reason)
}
