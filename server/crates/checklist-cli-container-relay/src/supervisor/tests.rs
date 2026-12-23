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

/// What the supervisor says after a recheck that found a changed channel. `meanwhile` happens while
/// that recheck runs.
async fn after_a_late_refusal(meanwhile: impl FnOnce(&Supervisor)) -> Result<(), Refusal> {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let supervisor = Supervisor::new(
        move || {
            probe.wait_until_released(Duration::from_secs(4));
            Err(Refusal::ExtraHolder)
        },
        RECHECK_BOUND,
        true,
    );
    assert_eq!(supervisor.check().await, Ok(()));
    gate.wait_entered().await;
    meanwhile(&supervisor);
    gate.release();
    gate.wait_finished().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    supervisor.is_verified_nonblocking()
}

/// CL-830: the client closed the channel while the recheck ran, so there is nothing to refuse.
#[tokio::test(flavor = "current_thread")]
async fn a_recheck_that_ends_after_the_channel_closed_refuses_nothing() {
    let closed = after_a_late_refusal(Supervisor::close).await;
    assert_eq!(closed, Err(Refusal::Unavailable));
    let open = after_a_late_refusal(|_| ()).await;
    assert_eq!(open, Err(Refusal::ExtraHolder));
}

/// A closed supervisor verifies nothing any more, and it keeps a refusal from before its end.
#[tokio::test(flavor = "current_thread")]
async fn a_closed_supervisor_stays_closed() {
    for (recheck, closed) in [
        (Ok(()), Refusal::Unavailable),
        (Err(Refusal::ExtraHolder), Refusal::ExtraHolder),
    ] {
        let supervisor = Supervisor::new(move || recheck, RECHECK_BOUND, false);
        assert_eq!(supervisor.check().await, recheck);
        supervisor.close();
        assert_eq!(supervisor.check().await, Err(closed));
        assert_eq!(supervisor.is_verified_nonblocking(), Err(closed));
    }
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

    // Once the bound passes, the channel treats the peer as unverified; the overdue
    // recheck keeps its slot, so no second one starts.
    tokio::time::sleep(bound + Duration::from_millis(40)).await;
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
    assert_eq!(gate.calls.load(Ordering::SeqCst), 1);

    // Releasing the late recheck with Ok(()) must never restore trust. CL-742: the
    // error did not latch, so the next call runs a fresh recheck that verifies.
    gate.release();
    gate.wait_finished().await;
    let late = supervisor.is_verified_nonblocking();
    assert_eq!(late, Err(Refusal::Unavailable));
    assert_eq!(supervisor.check().await, Ok(()));
    assert_eq!(gate.calls.load(Ordering::SeqCst), 2);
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
    let late = supervisor.is_verified_nonblocking();
    assert_eq!(late, Err(Refusal::Unavailable));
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
async fn panicking_recheck_fails_closed() {
    let supervisor = Supervisor::new(|| panic!("simulated recheck panic"), RECHECK_BOUND, false);
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
}

/// CL-742: an operating error refuses only its call; the next call runs a fresh
/// recheck that verifies. A refusal of the channel after it still latches.
#[tokio::test(flavor = "current_thread")]
async fn an_operating_error_refuses_one_call_and_a_refusal_still_latches() {
    let results = [Err(Refusal::Unavailable), Ok(()), Err(Refusal::ExtraHolder)];
    let runs = Arc::new(AtomicUsize::new(0));
    let seen = Arc::clone(&runs);
    let recheck = move || results[seen.fetch_add(1, Ordering::SeqCst).min(2)];
    let supervisor = Supervisor::new(recheck, Duration::from_millis(50), false);
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
    assert_eq!(supervisor.check().await, Ok(()));
    tokio::time::sleep(Duration::from_millis(60)).await;
    assert_eq!(supervisor.check().await, Err(Refusal::ExtraHolder));
    assert_eq!(supervisor.check().await, Err(Refusal::ExtraHolder));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        3,
        "a latched refusal runs no recheck"
    );
}

/// CL-830: a call that a slow recheck refused can say how long that recheck runs. A finished
/// recheck leaves nothing to explain; it logged its own reason.
#[tokio::test(flavor = "current_thread")]
async fn only_a_running_recheck_explains_an_unavailable_call() {
    let gate = TestGate::new();
    let probe = Arc::clone(&gate);
    let recheck = move || {
        probe.wait_until_released(Duration::from_secs(4));
        Err(Refusal::Unavailable)
    };
    let bound = Duration::from_millis(80);
    let supervisor = Supervisor::new(recheck, bound, false);
    assert_eq!(supervisor.unfinished(), None);
    assert_eq!(supervisor.check().await, Err(Refusal::Unavailable));
    assert!(supervisor.unfinished().is_some_and(|time| time >= bound));
    gate.release();
    gate.wait_finished().await;
    while supervisor.unfinished().is_some() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let state = supervisor.is_verified_nonblocking();
    assert_eq!(state, Err(Refusal::Unavailable));
}
