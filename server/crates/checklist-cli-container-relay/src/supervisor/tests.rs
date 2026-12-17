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
        let _ = self
            .signal
            .wait_timeout_while(guard, timeout, |released| !*released);
        self.finished.store(true, Ordering::SeqCst);
    }

    pub(crate) fn release(&self) {
        let mut released = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        *released = true;
        self.signal.notify_all();
    }

    pub(crate) fn is_finished(&self) -> bool {
        self.finished.load(Ordering::SeqCst)
    }

    pub(crate) async fn wait_entered(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !self.entered.load(Ordering::SeqCst) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "blocking recheck did not start"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub(crate) async fn wait_finished(&self) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while !self.finished.load(Ordering::SeqCst) {
            assert!(
                tokio::time::Instant::now() < deadline,
                "blocking recheck did not finish"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

#[tokio::test(flavor = "current_thread")]
async fn stalled_recheck_does_not_block_verified_channel_or_spawn_duplicates() {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let supervisor = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(4));
            Ok(())
        },
        RECHECK_BOUND,
        true,
    );

    let start = Instant::now();
    assert_eq!(supervisor.check().await, Ok(()));
    gate.wait_entered().await;
    assert_eq!(supervisor.check().await, Ok(()));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert!(!gate.finished.load(Ordering::SeqCst));
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);

    gate.release();
}

#[tokio::test(flavor = "current_thread")]
async fn failed_recheck_latches_exact_refusal_fail_closed() {
    let fail = Arc::new(AtomicBool::new(true));
    let probe = Arc::clone(&fail);
    let supervisor = Supervisor::new(
        move || {
            (!probe.load(Ordering::SeqCst))
                .then_some(())
                .ok_or(Refusal::ExtraHolder)
        },
        RECHECK_BOUND,
        false,
    );

    assert_eq!(supervisor.check().await, Err(Refusal::ExtraHolder));
    assert_eq!(
        supervisor.is_verified_nonblocking(),
        Err(Refusal::ExtraHolder)
    );
    // Even if the underlying probe would later pass, the failure stays latched.
    fail.store(false, Ordering::SeqCst);
    assert_eq!(supervisor.check().await, Err(Refusal::ExtraHolder));
}

#[tokio::test(flavor = "current_thread")]
async fn overdue_recheck_times_out_fail_closed_and_ignores_late_success() {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let bound = Duration::from_millis(120);
    let supervisor = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(3));
            Ok(())
        },
        bound,
        true,
    );

    // First call kicks off the stalled recheck and proceeds while fresh.
    assert_eq!(supervisor.check().await, Ok(()));
    gate.wait_entered().await;

    // Once the bound passes, the channel treats the peer as unverified.
    tokio::time::sleep(bound + Duration::from_millis(40)).await;
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
    assert_eq!(
        supervisor.is_verified_nonblocking(),
        Err(Refusal::Unavailable)
    );

    // Releasing the late recheck with Ok(()) must never restore trust.
    gate.release();
    gate.wait_finished().await;
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
}

#[tokio::test(flavor = "current_thread")]
async fn late_completed_ok_recheck_never_silently_extends_trust() {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let bound = Duration::from_millis(80);
    let supervisor = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(2));
            Ok(())
        },
        bound,
        true,
    );
    assert_eq!(supervisor.check().await, Ok(()));
    gate.wait_entered().await;
    tokio::time::sleep(bound + Duration::from_millis(40)).await;
    gate.release();
    gate.wait_finished().await;
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
}

#[tokio::test(flavor = "current_thread")]
async fn unverified_waiter_times_out_while_runtime_stays_responsive() {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let bound = Duration::from_millis(150);
    let supervisor = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(3));
            Ok(())
        },
        bound,
        false,
    );

    let sup = supervisor.clone();
    let waiter = tokio::spawn(async move { sup.check().await });
    gate.wait_entered().await;

    // While the blocking thread is stalled, another task on the single-thread runtime runs.
    let progress = Instant::now();
    tokio::task::yield_now().await;
    assert!(progress.elapsed() < Duration::from_millis(50));

    let outcome = waiter.await.unwrap();
    assert_eq!(outcome, Err(Refusal::Unavailable));
    gate.release();
}

#[tokio::test(flavor = "current_thread")]
async fn panicking_recheck_latches_fail_closed() {
    let supervisor = Supervisor::new(|| panic!("simulated recheck panic"), RECHECK_BOUND, false);
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
}
