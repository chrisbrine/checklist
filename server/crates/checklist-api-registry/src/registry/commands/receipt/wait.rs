use super::{BoundReceipt, WaitedReceipt};
use checklist_store_admission::is_pending_operation;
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
pub(super) const RECEIPT_WAKE_MARGIN: Duration = Duration::from_millis(600);
const RECEIPT_MAX_WAKE_MARGIN: Duration = Duration::from_secs(2);
const RECEIPT_RETRY_MARGIN: Duration = Duration::from_millis(50);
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
    let (deadline, mut wakes, mut margin) =
        (Instant::now() + duration, Some(wakes), RECEIPT_WAKE_MARGIN);
    while Instant::now() < deadline {
        if let Some(rx) = wakes.as_mut() {
            rx.borrow_and_update();
        }
        let started = Instant::now();
        let result = read_before_deadline(observe(), deadline).await;
        let observed_at = Instant::now();
        if observed_at >= deadline {
            break;
        }
        if result.is_ok() {
            let read_margin = observed_at
                .saturating_duration_since(started)
                .saturating_mul(2);
            margin = margin.max(read_margin).min(RECEIPT_MAX_WAKE_MARGIN);
        }
        match next_step(result, observed_at, deadline, margin) {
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
    wake_margin: Duration,
) -> WaitStep {
    let remaining = deadline.saturating_duration_since(observed_at);
    match result {
        Ok(receipt) => {
            let reply = observed_reply(receipt, true);
            if reply.2 == Some(true) || remaining <= wake_margin + RECEIPT_MIN_WAIT {
                return WaitStep::Reply(Ok(reply));
            }
            let final_at = observed_at + (remaining - wake_margin);
            WaitStep::WaitUntil((observed_at + RECEIPT_FALLBACK_INTERVAL).min(final_at))
        }
        Err(error) if !retryable_receipt_read(&error) => WaitStep::Reply(Err(error)),
        Err(_) if remaining <= RECEIPT_RETRY_INTERVAL + RECEIPT_RETRY_MARGIN => WaitStep::Expired,
        Err(_) => WaitStep::RetryAt(observed_at + RECEIPT_RETRY_INTERVAL),
    }
}

async fn wait_until_next_check(wakes: &mut Option<watch::Receiver<()>>, fallback_at: Instant) {
    if let Some(rx) = wakes.as_mut()
        && !matches!(timeout_at(fallback_at, rx.changed()).await, Ok(Err(_)))
    {
        return;
    }
    *wakes = None;
    sleep_until(fallback_at).await;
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
    matches!(error, AuthError::Store(e) if matches!(e.sqlstate(), Some("55P03" | "40001" | "40P01")))
}

fn observed_reply((receipt, raw, reason): BoundReceipt, waited: bool) -> WaitedReceipt {
    let done = !is_pending_operation(&receipt);
    (receipt, raw, waited.then_some(done), reason)
}
