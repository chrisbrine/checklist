use super::*;
use std::sync::{
    Condvar,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

pub(crate) struct TestGate {
    entered: AtomicBool,
    finished: AtomicBool,
    calls: AtomicUsize,
    lock: Mutex<bool>,
    signal: Condvar,
}
impl TestGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            calls: AtomicUsize::new(0),
            lock: Mutex::new(false),
            signal: Condvar::new(),
        })
    }
    pub(crate) fn wait_until_released(&self, timeout: Duration) {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.entered.store(true, Ordering::SeqCst);
        let guard = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let _ = self.signal.wait_timeout_while(guard, timeout, |r| !*r);
        self.finished.store(true, Ordering::SeqCst);
    }
    pub(crate) fn release(&self) {
        *self.lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.signal.notify_all();
    }
    pub(crate) fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }
    pub(crate) async fn wait_entered(&self) {
        wait_flag(&self.entered, Duration::from_secs(2), "start").await;
    }
    pub(crate) async fn wait_finished(&self) {
        wait_flag(&self.finished, Duration::from_secs(5), "finish").await;
    }
}
async fn wait_flag(flag: &AtomicBool, budget: Duration, what: &str) {
    let deadline = tokio::time::Instant::now() + budget;
    while !flag.load(Ordering::SeqCst) {
        assert!(
            tokio::time::Instant::now() < deadline,
            "recheck did not {what}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
#[tokio::test(flavor = "current_thread")]
async fn stalled_recheck_does_not_block_verified_channel_or_spawn_duplicates() {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let sup = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(4));
            Ok(())
        },
        RECHECK_BOUND,
        true,
    );
    sup.age_verified_by(RECHECK_BOUND / 2);
    let start = Instant::now();
    assert_eq!(sup.check().await, Ok(()));
    gate.wait_entered().await;
    assert_eq!(sup.check().await, Ok(()));
    assert!(start.elapsed() < Duration::from_secs(1) && !gate.finished.load(Ordering::SeqCst));
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    gate.release();
}
#[tokio::test(flavor = "current_thread")]
async fn failed_recheck_latches_exact_refusal_fail_closed() {
    let fail = Arc::new(AtomicBool::new(true));
    let probe = Arc::clone(&fail);
    let sup = Supervisor::new(
        move || {
            (!probe.load(Ordering::SeqCst))
                .then_some(())
                .ok_or(Refusal::ExtraHolder)
        },
        RECHECK_BOUND,
        false,
    );
    assert_eq!(sup.check().await, Err(Refusal::ExtraHolder));
    assert_eq!(sup.is_verified_nonblocking(), Err(Refusal::ExtraHolder));
    fail.store(false, Ordering::SeqCst);
    assert_eq!(sup.check().await, Err(Refusal::ExtraHolder));
}
async fn after_a_late_refusal(meanwhile: impl FnOnce(&Supervisor)) -> Result<(), Refusal> {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let sup = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(4));
            Err(Refusal::ExtraHolder)
        },
        RECHECK_BOUND,
        true,
    );
    sup.age_verified_by(RECHECK_BOUND / 2);
    assert_eq!(sup.check().await, Ok(()));
    gate.wait_entered().await;
    meanwhile(&sup);
    gate.release();
    gate.wait_finished().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    sup.is_verified_nonblocking()
}
#[tokio::test(flavor = "current_thread")]
async fn a_recheck_that_ends_after_the_channel_closed_refuses_nothing() {
    assert_eq!(
        after_a_late_refusal(Supervisor::close).await,
        Err(Refusal::Unavailable)
    );
    assert_eq!(
        after_a_late_refusal(|_| ()).await,
        Err(Refusal::ExtraHolder)
    );
}
#[tokio::test(flavor = "current_thread")]
async fn a_closed_supervisor_stays_closed() {
    for (recheck, closed) in [
        (Ok(()), Refusal::Unavailable),
        (Err(Refusal::ExtraHolder), Refusal::ExtraHolder),
    ] {
        let sup = Supervisor::new(move || recheck, RECHECK_BOUND, false);
        assert_eq!(sup.check().await, recheck);
        sup.close();
        assert_eq!(sup.check().await, Err(closed));
        assert_eq!(sup.is_verified_nonblocking(), Err(closed));
    }
}
async fn start_stalled(bound: Duration, hold: Duration) -> (Arc<TestGate>, Supervisor) {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let sup = Supervisor::new(
        move || {
            probe.wait_until_released(hold);
            Ok(())
        },
        bound,
        true,
    );
    sup.age_verified_by(bound / 2);
    assert_eq!(sup.check().await, Ok(()));
    gate.wait_entered().await;
    (gate, sup)
}
#[tokio::test(flavor = "current_thread")]
async fn overdue_recheck_times_out_fail_closed_and_ignores_late_success() {
    let bound = Duration::from_millis(120);
    let (gate, sup) = start_stalled(bound, Duration::from_secs(3)).await;
    tokio::time::sleep(bound + Duration::from_millis(40)).await;
    assert_eq!(sup.check().await, Err(Refusal::Unavailable));
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);
    gate.release();
    gate.wait_finished().await;
    assert_eq!(sup.is_verified_nonblocking(), Err(Refusal::Unavailable));
    assert_eq!(sup.check().await, Ok(()));
    assert_eq!(gate.calls.load(Ordering::SeqCst), 2);
}
#[tokio::test(flavor = "current_thread")]
async fn late_completed_ok_recheck_never_silently_extends_trust() {
    let bound = Duration::from_millis(80);
    let (gate, sup) = start_stalled(bound, Duration::from_secs(2)).await;
    tokio::time::sleep(bound + Duration::from_millis(40)).await;
    gate.release();
    gate.wait_finished().await;
    assert_eq!(sup.is_verified_nonblocking(), Err(Refusal::Unavailable));
}
#[tokio::test(flavor = "current_thread")]
async fn unverified_waiter_times_out_while_runtime_stays_responsive() {
    let (gate, bound) = (TestGate::new(), Duration::from_millis(150));
    let probe = Arc::clone(&gate);
    let sup = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(3));
            Ok(())
        },
        bound,
        false,
    );
    let clone = sup.clone();
    let waiter = tokio::spawn(async move { clone.check().await });
    gate.wait_entered().await;
    let progress = Instant::now();
    tokio::task::yield_now().await;
    assert!(progress.elapsed() < Duration::from_millis(50));
    assert_eq!(waiter.await.unwrap(), Err(Refusal::Unavailable));
    gate.release();
}
#[tokio::test(flavor = "current_thread")]
async fn panicking_recheck_fails_closed() {
    let sup = Supervisor::new(|| panic!("simulated recheck panic"), RECHECK_BOUND, false);
    assert_eq!(sup.check().await, Err(Refusal::Unavailable));
    assert_eq!(sup.check().await, Err(Refusal::Unavailable));
}
#[tokio::test(flavor = "current_thread")]
async fn an_operating_error_refuses_one_call_and_a_refusal_still_latches() {
    let results = [Err(Refusal::Unavailable), Ok(()), Err(Refusal::ExtraHolder)];
    let runs = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&runs);
    let sup = Supervisor::new(
        move || results[seen.fetch_add(1, Ordering::SeqCst).min(2)],
        Duration::from_millis(50),
        false,
    );
    assert_eq!(sup.check().await, Err(Refusal::Unavailable));
    assert_eq!(sup.check().await, Ok(()));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(sup.check().await, Err(Refusal::ExtraHolder));
    assert_eq!(sup.check().await, Err(Refusal::ExtraHolder));
    assert_eq!(runs.load(Ordering::SeqCst), 3);
}
#[tokio::test(flavor = "current_thread")]
async fn only_a_running_recheck_explains_an_unavailable_call() {
    let (gate, bound) = (TestGate::new(), Duration::from_millis(80));
    let probe = Arc::clone(&gate);
    let sup = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(4));
            Err(Refusal::Unavailable)
        },
        bound,
        false,
    );
    assert_eq!(sup.unfinished(), None);
    assert_eq!(sup.check().await, Err(Refusal::Unavailable));
    assert!(sup.unfinished().is_some_and(|t| t >= bound));
    gate.release();
    gate.wait_finished().await;
    while sup.unfinished().is_some() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(sup.is_verified_nonblocking(), Err(Refusal::Unavailable));
}
#[tokio::test(flavor = "current_thread")]
async fn fresh_checks_within_refresh_threshold_skip_background_rechecks() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&calls);
    let sup = Supervisor::new(
        move || {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
        RECHECK_BOUND,
        true,
    );
    for _ in 0..5 {
        assert_eq!(sup.check().await, Ok(()));
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    sup.age_verified_by(RECHECK_BOUND / 2);
    assert_eq!(sup.check().await, Ok(()));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while calls.load(Ordering::SeqCst) == 0 {
        assert!(tokio::time::Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(sup.check().await, Ok(()));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
