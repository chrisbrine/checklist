//! The two worker loops the benchmark compares. `legacy` repeats the loop before
//! CL-714: every lane claims on each timer tick and on every change or job wake.
//! `routed` runs the production lane driver. Both claim with the same lane limits.

use super::support::{lane, outcome};
use checklist_store_runtime::{
    Store,
    base::fixture,
    events::{Wake, WakeListener},
    production::{Horizon, LaneDriver, Outcome, Turn},
    queues::{LaneSpec, OpenJobs},
};
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{
    Mutex,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::time::{Instant, Interval, MissedTickBehavior, interval};

/// One modelled worker process: its lanes and how many jobs each claim may take.
pub(crate) struct Process {
    pub(crate) lanes: Vec<(&'static str, u8)>,
    /// The legacy loop also wakes on change and job notifications.
    pub(crate) wakes: bool,
    /// The legacy loop settles orphaned request operations every turn.
    pub(crate) reclaims: bool,
}

#[derive(Default)]
pub(crate) struct Counters {
    pub(crate) claims: AtomicU64,
    pub(crate) useful: AtomicU64,
    pub(crate) probes: AtomicU64,
    pub(crate) reclaims: AtomicU64,
    pub(crate) completes: AtomicU64,
    /// Client time spent in claim, probe and reclaim calls.
    pub(crate) db_micros: AtomicU64,
    pub(crate) enqueued: Mutex<HashMap<String, Instant>>,
    pub(crate) latencies: Mutex<Vec<Duration>>,
}

impl Counters {
    fn timed(&self, since: Instant) {
        let micros = u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX);
        self.db_micros.fetch_add(micros, Ordering::Relaxed);
    }

    pub(crate) fn snapshot(&self) -> [u64; 6] {
        let load = |counter: &AtomicU64| counter.load(Ordering::Relaxed);
        [
            load(&self.claims),
            load(&self.useful),
            load(&self.probes),
            load(&self.reclaims),
            load(&self.completes),
            load(&self.db_micros),
        ]
    }
}

/// Claim once from one lane and complete what it got. True when it got a job.
async fn claim_lane(store: &Store, kind: &str, limit: u8, counters: &Counters) -> bool {
    let started = Instant::now();
    let leases = store.claim_jobs(&lane(kind), limit).await.unwrap();
    counters.timed(started);
    counters.claims.fetch_add(1, Ordering::Relaxed);
    let now = Instant::now();
    for lease in &leases {
        let sent = counters.enqueued.lock().unwrap().remove(&lease.target_id);
        if let Some(sent) = sent {
            counters.latencies.lock().unwrap().push(now - sent);
        }
        store.complete_job(lease).await.unwrap();
        counters.completes.fetch_add(1, Ordering::Relaxed);
    }
    if !leases.is_empty() {
        counters.useful.fetch_add(1, Ordering::Relaxed);
    }
    !leases.is_empty()
}

pub(crate) async fn legacy(
    store: &Store,
    process: &Process,
    tick: Duration,
    pool: PgPool,
    c: &Counters,
) {
    let mut timer = interval(tick);
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut listener = WakeListener::connect_pool(&pool).await.unwrap();
    loop {
        legacy_wait(&mut timer, &mut listener, process.wakes).await;
        let mut active = false;
        for &(kind, limit) in &process.lanes {
            active |= claim_lane(store, kind, limit, c).await;
        }
        if process.reclaims {
            let started = Instant::now();
            fixture::admission(store)
                .reclaim_request_operations()
                .await
                .unwrap();
            c.timed(started);
            c.reclaims.fetch_add(1, Ordering::Relaxed);
        }
        if active && !process.wakes {
            timer.reset_immediately();
        }
    }
}

/// The legacy loop woke on its timer and, in the application worker, on every
/// change or job notification.
async fn legacy_wait(timer: &mut Interval, listener: &mut WakeListener, wakes: bool) {
    if !wakes {
        timer.tick().await;
        return;
    }
    let mut healthy = true;
    let woken = async { healthy = matches!(listener.next().await, Ok(Wake::Changes | Wake::Jobs)) };
    tokio::select! {
        _ = timer.tick() => (),
        () = woken => (),
    }
    assert!(healthy, "the legacy listener failed");
}

/// Counts and times every horizon read.
struct Counted<'a>(&'a Store, &'a Counters);

impl Horizon for Counted<'_> {
    async fn open_jobs(
        &self,
        kinds: &[&str],
    ) -> Result<Vec<OpenJobs>, checklist_store_core::Error> {
        let started = Instant::now();
        let jobs = self.0.open_jobs(kinds).await;
        self.1.timed(started);
        self.1.probes.fetch_add(1, Ordering::Relaxed);
        jobs
    }
}

pub(crate) fn specs(process: &Process) -> Vec<LaneSpec> {
    process
        .lanes
        .iter()
        .map(|&(kind, _)| LaneSpec::kind(kind))
        .collect()
}

pub(crate) async fn routed(store: &Store, process: &Process, mut lanes: LaneDriver, c: &Counters) {
    let horizon = Counted(store, c);
    loop {
        lanes.ready().await;
        let Some(turn) = lanes.due_turn(&horizon).await.unwrap() else {
            continue;
        };
        let due = match &turn {
            Turn::All => (0..process.lanes.len()).collect(),
            Turn::Lanes(due) => due.clone(),
        };
        if due.is_empty() {
            lanes.record_turn(&turn, Outcome::Empty);
        }
        for index in due {
            let (kind, limit) = process.lanes[index];
            let worked = claim_lane(store, kind, limit, c).await;
            let outcome = outcome(worked);
            lanes.record_turn(&Turn::Lanes(vec![index]), outcome);
        }
    }
}
