use super::admission_end::{EndPolicy, finish_admission_with};
use super::*;
use std::{
    future::ready,
    sync::atomic::{AtomicUsize, Ordering},
};
use uuid::Uuid;

const FAST_END_POLICY: EndPolicy = EndPolicy {
    round_timeout: Duration::from_millis(40),
    retry_delays: &[Duration::from_millis(5), Duration::from_millis(10)],
};

async fn flaky_end(attempt: usize) -> Result<(), Error> {
    match attempt {
        0 => Err(Error::Unavailable),
        1 => {
            tokio::time::sleep(Duration::from_millis(100)).await;
            Ok(())
        }
        _ => Ok(()),
    }
}

async fn run_end<F, Fut>(deadline: Instant, end_fn: F) -> bool
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    finish_admission_with(
        Uuid::new_v4(),
        Uuid::new_v4(),
        deadline,
        FAST_END_POLICY,
        end_fn,
    )
    .await
}

#[tokio::test]
async fn finish_admission_retries_transient_errors_and_timeouts_until_success() {
    let attempts = AtomicUsize::new(0);
    let ended = run_end(Instant::now() + Duration::from_secs(5), || {
        flaky_end(attempts.fetch_add(1, Ordering::SeqCst))
    })
    .await;
    assert!(ended);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn finish_admission_gives_up_after_bounded_rounds_or_expired_deadline() {
    let attempts = AtomicUsize::new(0);
    let ended = run_end(Instant::now() + Duration::from_secs(5), || {
        attempts.fetch_add(1, Ordering::SeqCst);
        ready(Err(Error::Unavailable))
    })
    .await;
    assert!(!ended);
    assert_eq!(attempts.load(Ordering::SeqCst), 3);

    let expired_attempts = AtomicUsize::new(0);
    let expired = run_end(Instant::now(), || {
        expired_attempts.fetch_add(1, Ordering::SeqCst);
        ready(Err(Error::Unavailable))
    })
    .await;
    assert!(!expired);
    assert_eq!(expired_attempts.load(Ordering::SeqCst), 1);
}
