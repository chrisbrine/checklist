//! Off-thread bounded supervisor recheck for container host channels (CL-710, CL-742).

use crate::{Refusal, unavailable};
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};
use tokio::sync::watch;

/// Maximum time a passing verification stays fresh and maximum wall time for one recheck.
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
    refresh_after: Duration,
    inner: Arc<Mutex<Inner>>,
    updates: watch::Sender<u64>,
}

impl Supervisor {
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
            refresh_after: bound / 2,
            inner: Arc::new(Mutex::new(inner)),
            updates,
        }
    }

    #[cfg(test)]
    pub(crate) fn age_verified_by(&self, age: Duration) {
        let mut inner = lock_state(&self.inner);
        if let Some(at) = inner.verified_at.as_mut() {
            *at = Instant::now().checked_sub(age).unwrap_or(*at);
        }
    }

    pub async fn check(&self) -> Result<(), Refusal> {
        let outcome = self.verified().await;
        if let (Err(Refusal::Unavailable), Some(time)) = (outcome, self.unfinished()) {
            let limit = self.bound;
            return Err(unavailable(format_args!(
                "a call was not sent: the recheck of its channel runs for {time:.1?} (limit {limit:?})"
            )));
        }
        outcome
    }

    /// The channel ended (CL-830). Every later check is refused.
    pub fn close(&self) {
        let mut inner = lock_state(&self.inner);
        inner.in_flight = None;
        inner.failed.get_or_insert(Refusal::Unavailable);
    }

    async fn verified(&self) -> Result<(), Refusal> {
        let Some((generation, rx, deadline)) = self.prepare_check()? else {
            return Ok(());
        };
        self.wait_for(generation, rx, deadline).await
    }

    fn unfinished(&self) -> Option<Duration> {
        lock_state(&self.inner)
            .in_flight
            .map(|f| f.started_at.elapsed())
    }

    fn check_live_state(&self, inner: &Inner, now: Instant) -> Result<(), Refusal> {
        if let Some(refusal) = inner.failed {
            return Err(refusal);
        }
        if is_overdue(inner.in_flight, now, self.bound) {
            return Err(Refusal::Unavailable);
        }
        Ok(())
    }

    fn prepare_check(
        &self,
    ) -> Result<Option<(u64, watch::Receiver<u64>, tokio::time::Instant)>, Refusal> {
        let mut inner = lock_state(&self.inner);
        let now = Instant::now();
        self.check_live_state(&inner, now)?;
        let age = inner
            .verified_at
            .map(|at| now.saturating_duration_since(at));
        let fresh = age.is_some_and(|e| e < self.bound);
        if age.is_none_or(|e| e >= self.refresh_after) && inner.in_flight.is_none() {
            self.start_in_flight(&mut inner, now);
        }
        if fresh {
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

    pub fn is_verified_nonblocking(&self) -> Result<(), Refusal> {
        let inner = lock_state(&self.inner);
        let now = Instant::now();
        self.check_live_state(&inner, now)?;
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
        let sup = self.clone();
        tokio::task::spawn_blocking(move || run_recheck(&sup, generation));
    }

    async fn wait_for(
        &self,
        generation: u64,
        mut rx: watch::Receiver<u64>,
        deadline: tokio::time::Instant,
    ) -> Result<(), Refusal> {
        let mut outcome = None;
        while outcome.is_none() {
            outcome = self.step_wait(generation, &mut rx, deadline).await;
        }
        outcome.expect("loop exits with outcome")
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
        let inner = lock_state(&self.inner);
        if let Err(refusal) = self.check_live_state(&inner, Instant::now()) {
            return Some(Err(refusal));
        }
        self.finished(&inner, generation)
    }

    fn timeout_generation(&self, generation: u64) -> Result<(), Refusal> {
        let inner = lock_state(&self.inner);
        inner
            .failed
            .map(Err)
            .or_else(|| self.finished(&inner, generation))
            .unwrap_or(Err(Refusal::Unavailable))
    }

    fn finished(&self, inner: &Inner, generation: u64) -> Option<Result<(), Refusal>> {
        let fresh = is_fresh(inner.verified_at, Instant::now(), self.bound);
        let done = inner.in_flight.is_none_or(|f| f.generation != generation);
        done.then_some(fresh.then_some(()).ok_or(Refusal::Unavailable))
    }
}

fn run_recheck(sup: &Supervisor, generation: u64) {
    let result = catch_unwind(AssertUnwindSafe(|| (sup.recheck)()))
        .unwrap_or_else(|_| Err(unavailable("the recheck of a channel panicked")));
    finish_in_flight(sup, generation, result);
}
fn finish_in_flight(sup: &Supervisor, generation: u64, result: Result<(), Refusal>) {
    let mut inner = lock_state(&sup.inner);
    if inner.failed.is_some() {
        return;
    }
    let Some(flight) = inner.in_flight.take_if(|f| f.generation == generation) else {
        return;
    };
    let time = flight.started_at.elapsed();
    match result {
        Ok(()) if time < sup.bound => inner.verified_at = Some(Instant::now()),
        Ok(()) => eprintln!(
            "checklist-container-host: the recheck of a channel passed too late, after {time:.1?} (limit {:?})",
            sup.bound
        ),
        Err(Refusal::Unavailable) => {}
        Err(refusal) => {
            eprintln!(
                "checklist-container-host: the recheck of a channel refused {}; it closes",
                refusal.code()
            );
            inner.failed = Some(refusal);
        }
    }
    inner.notice = inner.notice.wrapping_add(1);
    let _ = sup.updates.send(inner.notice);
}

fn is_fresh(verified_at: Option<Instant>, now: Instant, bound: Duration) -> bool {
    verified_at.is_some_and(|at| now.saturating_duration_since(at) < bound)
}
fn is_overdue(in_flight: Option<InFlight>, now: Instant, bound: Duration) -> bool {
    in_flight.is_some_and(|f| now.saturating_duration_since(f.started_at) >= bound)
}
fn lock_state(state: &Mutex<Inner>) -> MutexGuard<'_, Inner> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
pub(crate) mod tests;
