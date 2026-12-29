//! Lock-free on-access async trigger with single-flight coalescing (`CL-1030`).

#[cfg(test)]
mod tests;

use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicI64, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};

use checklist_store_core::Identity;
use checklist_store_integrations::{PendingWorkRegistration, register_pending_work_flag};
use time::OffsetDateTime;
use tokio::task::JoinHandle;

use crate::admission::RunnerFuture;

/// Short backoff (15 s) when write admission is closed, a check run is `Waiting`/`Queued`,
/// or a transient error requires a follow-up probe on a later access.
pub(super) const SHORT_RETRY_DELAY_MS: i64 = 15_000;

/// Async pass executed in the background when an authenticated access triggers work.
/// Returns the next epoch millisecond when another probe should be allowed (`i64::MAX` for none).
pub trait AccessPassRunner: Send + Sync + 'static {
    fn run_pass(&self) -> RunnerFuture<'_, i64>;
}

/// Health/metrics probes and unauthenticated public discovery/challenge routes must never
/// trigger integration syncs or write-back drains (`CL-1030`).
pub fn is_excluded_access_path(path: &str) -> bool {
    is_health_probe_path(path) || is_unauthenticated_public_path(path)
}

fn is_health_probe_path(path: &str) -> bool {
    matches!(
        path,
        "/health/live"
            | "/health/ready"
            | "/healthz"
            | "/readyz"
            | "/metrics"
            | "/v1/healthz"
            | "/_health/ready"
    ) || path.starts_with("/health/")
        || path.starts_with("/_health/")
}

fn is_unauthenticated_public_path(path: &str) -> bool {
    matches!(path, "/v1/service" | "/v1/auth/owner/reauth/challenge")
}

/// Current wall-clock time as milliseconds since Unix epoch.
pub(super) fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Convert `OffsetDateTime` to Unix epoch milliseconds (saturating at `i64::MAX`).
pub(super) fn datetime_to_epoch_ms(ts: OffsetDateTime) -> i64 {
    let millis = ts.unix_timestamp_nanos() / 1_000_000;
    i64::try_from(millis).unwrap_or(if millis < 0 { 0 } else { i64::MAX })
}

struct TriggerState {
    next_probe_epoch_ms: AtomicI64,
    in_flight: AtomicBool,
    dirty: Arc<AtomicBool>,
    stopped: AtomicBool,
    task: Mutex<Option<JoinHandle<()>>>,
    registration: Mutex<Option<PendingWorkRegistration>>,
}

/// Non-blocking, single-flight on-access async trigger shared across HTTP/MCP/browser/webhook routes.
pub struct OnAccessTrigger<R: AccessPassRunner> {
    state: Arc<TriggerState>,
    runner: Arc<R>,
}

impl<R: AccessPassRunner> Clone for OnAccessTrigger<R> {
    fn clone(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            runner: Arc::clone(&self.runner),
        }
    }
}

impl<R: AccessPassRunner> OnAccessTrigger<R> {
    /// Create a trigger bound to `identity` with `next_probe_epoch_ms = 0` so the very first
    /// valid access after startup reconciles orphans, queued runs, pending actions, and schedule.
    pub fn new(identity: Identity, runner: Arc<R>) -> Self {
        let dirty = Arc::new(AtomicBool::new(false));
        let registration = register_pending_work_flag(identity, Arc::clone(&dirty));
        Self {
            state: Arc::new(TriggerState {
                next_probe_epoch_ms: AtomicI64::new(0),
                in_flight: AtomicBool::new(false),
                dirty,
                stopped: AtomicBool::new(false),
                task: Mutex::new(None),
                registration: Mutex::new(Some(registration)),
            }),
            runner,
        }
    }

    /// Fast-path non-blocking access hook: returns `false` with zero locks, zero spawns, and
    /// zero DB queries whenever `dirty == false && now_ms < next_probe_epoch_ms`.
    pub fn on_access(&self) -> bool {
        if self.state.stopped.load(Ordering::Acquire) {
            return false;
        }
        let dirty = self.state.dirty.load(Ordering::SeqCst);
        if !dirty && now_epoch_ms() < self.state.next_probe_epoch_ms.load(Ordering::Acquire) {
            return false;
        }
        self.try_spawn_pass()
    }

    /// Mark waiting integration work dirty (post-commit) and immediately attempt an async pass.
    pub fn mark_pending_and_on_access(&self) -> bool {
        self.state.dirty.store(true, Ordering::SeqCst);
        self.on_access()
    }

    /// Stop future spawns, unregister the dirty hook, and abort any currently running pass.
    pub fn stop(&self) {
        self.state.stopped.store(true, Ordering::SeqCst);
        let reg = self
            .state
            .registration
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
        drop(reg);
        if let Some(handle) = self
            .state
            .task
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            handle.abort();
        }
    }

    fn try_spawn_pass(&self) -> bool {
        if self.state.stopped.load(Ordering::SeqCst) {
            return false;
        }
        if self
            .state
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return false;
        }
        let mut slot = self.state.task.lock().unwrap_or_else(|p| p.into_inner());
        if self.state.stopped.load(Ordering::SeqCst) {
            self.state.in_flight.store(false, Ordering::SeqCst);
            return false;
        }
        let handle = tokio::spawn(run_pass_loop(
            Arc::clone(&self.state),
            Arc::clone(&self.runner),
        ));
        *slot = Some(handle);
        true
    }
}

struct InFlightGuard<'a>(&'a TriggerState, bool);

impl Drop for InFlightGuard<'_> {
    fn drop(&mut self) {
        if self.1 {
            self.0.in_flight.store(false, Ordering::SeqCst);
        }
    }
}

async fn run_pass_loop<R: AccessPassRunner>(state: Arc<TriggerState>, runner: Arc<R>) {
    let mut guard = InFlightGuard(&state, true);
    loop {
        if state.stopped.load(Ordering::Acquire) {
            return;
        }
        state.dirty.store(false, Ordering::SeqCst);
        let next_ms = runner.run_pass().await;
        state.next_probe_epoch_ms.store(next_ms, Ordering::Release);

        if has_pending_dirty(&state) {
            tokio::task::yield_now().await;
            continue;
        }
        guard.1 = false;
        state.in_flight.store(false, Ordering::SeqCst);
        if try_reacquire_for_dirty(&state) {
            guard.1 = true;
            tokio::task::yield_now().await;
            continue;
        }
        return;
    }
}

fn try_reacquire_for_dirty(state: &TriggerState) -> bool {
    has_pending_dirty(state)
        && state
            .in_flight
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
}

fn has_pending_dirty(state: &TriggerState) -> bool {
    !state.stopped.load(Ordering::Acquire) && state.dirty.load(Ordering::SeqCst)
}
