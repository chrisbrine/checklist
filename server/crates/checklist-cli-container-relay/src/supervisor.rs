//! Off-thread bounded supervisor recheck for container host channels (CL-710).
//!
//! `Channel::recheck` walks cgroups, `/proc` descriptor tables and `sock_diag`.
//! Running it synchronously on a channel's single-thread Tokio runtime stalls
//! MCP calls and prevents the runtime from reading closed upstream sockets.
//! This supervisor runs each recheck on Tokio's blocking pool with a hard wall
//! bound so a slow scan never stalls the channel or silently extends trust, and
//! any failed, timed-out or panicked check latches fail-closed.

use crate::Refusal;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// Maximum time a passing verification remains fresh and maximum wall time one
/// off-thread recheck may run before the channel treats the peer as unverified.
pub const RECHECK_BOUND: Duration = Duration::from_secs(5);

type RecheckFn = Arc<dyn Fn() -> Result<(), Refusal> + Send + Sync>;

#[derive(Clone, Copy)]
struct InFlight {
    started_at: Instant,
    generation: u64,
}

struct Inner {
    verified_at: Option<Instant>,
    in_flight: Option<InFlight>,
    failed: Option<Refusal>,
    next_generation: u64,
    notice: u64,
}

/// Asynchronous off-thread recheck supervisor for one admitted container channel.
#[derive(Clone)]
pub struct Supervisor {
    recheck: RecheckFn,
    bound: Duration,
    inner: Arc<Mutex<Inner>>,
    updates: watch::Sender<u64>,
}

impl Supervisor {
    /// Create a supervisor for `recheck` with wall bound `bound`.
    ///
    /// Pass `initially_verified = true` only after admission already passed a
    /// synchronous recheck on the channel; pass `false` to require a fresh pass
    /// before the first call can proceed.
    pub fn new(
        recheck: impl Fn() -> Result<(), Refusal> + Send + Sync + 'static,
        bound: Duration,
        initially_verified: bool,
    ) -> Self {
        let (updates, _) = watch::channel(0);
        let inner = Inner {
            verified_at: initially_verified.then(Instant::now),
            in_flight: None,
            failed: None,
            next_generation: 1,
            notice: 0,
        };
        Self {
            recheck: Arc::new(recheck),
            bound,
            inner: Arc::new(Mutex::new(inner)),
            updates,
        }
    }

    /// Ensure the channel is verified within `bound`, running `recheck` on a
    /// blocking thread off the channel's Tokio runtime.
    pub async fn check(&self) -> Result<(), Refusal> {
        let Some((generation, rx, deadline)) = self.prepare_check()? else {
            return Ok(());
        };
        self.wait_for(generation, rx, deadline).await
    }

    fn check_live_state(&self, inner: &mut Inner, now: Instant) -> Result<(), Refusal> {
        if let Some(refusal) = inner.failed {
            return Err(refusal);
        }
        if is_overdue(inner.in_flight, now, self.bound) {
            self.latch_timeout(inner);
            return Err(Refusal::Unavailable);
        }
        Ok(())
    }

    fn prepare_check(
        &self,
    ) -> Result<Option<(u64, watch::Receiver<u64>, tokio::time::Instant)>, Refusal> {
        let mut inner = lock_state(&self.inner);
        let now = Instant::now();
        self.check_live_state(&mut inner, now)?;
        if inner.in_flight.is_none() {
            self.start_in_flight(&mut inner, now);
        }
        if is_fresh(inner.verified_at, now, self.bound) {
            return Ok(None);
        }
        let flight = inner.in_flight.expect("recheck started");
        let remaining = self
            .bound
            .saturating_sub(now.saturating_duration_since(flight.started_at));
        Ok(Some((
            flight.generation,
            self.updates.subscribe(),
            tokio::time::Instant::now() + remaining,
        )))
    }

    /// Non-blocking check for catalog discovery: fails closed on any recorded
    /// refusal, overdue in-flight recheck, or stale verification.
    pub fn is_verified_nonblocking(&self) -> Result<(), Refusal> {
        let mut inner = lock_state(&self.inner);
        let now = Instant::now();
        self.check_live_state(&mut inner, now)?;
        is_fresh(inner.verified_at, now, self.bound)
            .then_some(())
            .ok_or(Refusal::Unavailable)
    }

    fn start_in_flight(&self, inner: &mut Inner, now: Instant) {
        let generation = inner.next_generation;
        inner.next_generation = inner.next_generation.wrapping_add(1);
        inner.in_flight = Some(InFlight {
            started_at: now,
            generation,
        });
        let recheck = Arc::clone(&self.recheck);
        let state = Arc::clone(&self.inner);
        let updates = self.updates.clone();
        let bound = self.bound;
        tokio::task::spawn_blocking(move || {
            let result = match catch_unwind(AssertUnwindSafe(|| (recheck)())) {
                Ok(outcome) => outcome,
                Err(_) => Err(Refusal::Unavailable),
            };
            finish_in_flight(&state, &updates, generation, bound, result);
        });
    }

    async fn wait_for(
        &self,
        generation: u64,
        mut rx: watch::Receiver<u64>,
        deadline: tokio::time::Instant,
    ) -> Result<(), Refusal> {
        loop {
            match self.step_wait(generation, &mut rx, deadline).await {
                Some(outcome) => return outcome,
                None => continue,
            }
        }
    }

    async fn step_wait(
        &self,
        generation: u64,
        rx: &mut watch::Receiver<u64>,
        deadline: tokio::time::Instant,
    ) -> Option<Result<(), Refusal>> {
        if let Some(outcome) = self.poll_generation(generation) {
            return Some(outcome);
        }
        match tokio::time::timeout_at(deadline, rx.changed()).await {
            Err(_) => Some(self.timeout_generation(generation)),
            Ok(Ok(())) => None,
            Ok(Err(_)) => Some(Err(Refusal::Unavailable)),
        }
    }

    fn poll_generation(&self, generation: u64) -> Option<Result<(), Refusal>> {
        let mut inner = lock_state(&self.inner);
        if let Some(refusal) = inner.failed {
            return Some(Err(refusal));
        }
        if is_overdue(inner.in_flight, Instant::now(), self.bound) {
            self.latch_timeout(&mut inner);
            return Some(Err(Refusal::Unavailable));
        }
        let finished = inner
            .in_flight
            .is_none_or(|flight| flight.generation != generation);
        finished.then_some(Ok(()))
    }

    fn timeout_generation(&self, generation: u64) -> Result<(), Refusal> {
        let mut inner = lock_state(&self.inner);
        if let Some(refusal) = inner.failed {
            return Err(refusal);
        }
        let finished = inner
            .in_flight
            .is_none_or(|flight| flight.generation != generation);
        if finished {
            return Ok(());
        }
        self.latch_timeout(&mut inner);
        Err(Refusal::Unavailable)
    }

    fn latch_timeout(&self, inner: &mut Inner) {
        inner.in_flight = None;
        inner.failed = Some(Refusal::Unavailable);
        notify(inner, &self.updates);
    }
}

fn finish_in_flight(
    state: &Mutex<Inner>,
    updates: &watch::Sender<u64>,
    generation: u64,
    bound: Duration,
    result: Result<(), Refusal>,
) {
    let mut inner = lock_state(state);
    if inner.failed.is_some() {
        return;
    }
    let Some(flight) = inner.in_flight.take_if(|f| f.generation == generation) else {
        return;
    };
    if flight.started_at.elapsed() >= bound {
        inner.failed = Some(Refusal::Unavailable);
    } else if let Err(refusal) = result {
        inner.failed = Some(refusal);
    } else {
        inner.verified_at = Some(Instant::now());
    }
    notify(&mut inner, updates);
}

fn is_fresh(verified_at: Option<Instant>, now: Instant, bound: Duration) -> bool {
    verified_at.is_some_and(|at| now.saturating_duration_since(at) < bound)
}

fn is_overdue(in_flight: Option<InFlight>, now: Instant, bound: Duration) -> bool {
    in_flight.is_some_and(|flight| now.saturating_duration_since(flight.started_at) >= bound)
}

fn lock_state(state: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn notify(inner: &mut Inner, updates: &watch::Sender<u64>) {
    inner.notice = inner.notice.wrapping_add(1);
    let _ = updates.send(inner.notice);
}

#[cfg(test)]
pub(crate) mod tests;
