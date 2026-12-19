//! One worker process's lanes: routed wakes, due times and horizon reads.

use super::{Horizon, JobWakes, Outcome, Schedule, Timing};
use checklist_store_admission::queues::{LaneSpec, OpenJobs};
use checklist_store_core::Error;
use sqlx::PgPool;
use std::time::Duration;
use tokio::time::{Instant, sleep_until};

/// Settle orphaned request operations at most this often while any is open.
const RECLAIM_GAP: Duration = Duration::from_secs(15);

/// What a worker should do next.
#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Pass {
    /// The wake listener (re)subscribed and notifications may be lost: run every lane.
    Sweep,
    /// Claim from these lanes, as indices of the driver's specs.
    Lanes(Vec<usize>),
    /// Settle request operations whose driver stopped.
    Reclaim,
    /// Read when the lanes next fall due.
    Probe,
    /// Nothing is due; wait for [`LaneDriver::ready`].
    Idle,
}

/// A turn of a worker whose turns also keep housekeeping.
#[derive(Debug, Eq, PartialEq)]
pub enum Turn {
    /// May claim from every lane.
    All,
    /// May claim only from these lanes; none means housekeeping only.
    Lanes(Vec<usize>),
}

pub struct LaneDriver {
    specs: Vec<LaneSpec>,
    schedule: Schedule,
    wakes: JobWakes,
    /// Operation methods that run elsewhere; any other open operation job is a
    /// request operation for this worker to reclaim.
    elsewhere: Option<Vec<LaneSpec>>,
    reclaim_at: Option<Instant>,
    last_reclaim: Option<Instant>,
    housekeeping: Option<(Duration, Instant)>,
}

impl LaneDriver {
    /// Listen for the kinds of `specs` on a dedicated connection of `pool`.
    pub fn spawn(specs: Vec<LaneSpec>, pool: PgPool, timing: Timing) -> Self {
        let kinds = specs.iter().map(|spec| spec.kind).collect();
        Self {
            schedule: Schedule::new(specs.len(), timing, Instant::now()),
            wakes: JobWakes::spawn(pool, kinds),
            specs,
            elsewhere: None,
            reclaim_at: None,
            last_reclaim: None,
            housekeeping: None,
        }
    }

    /// Reclaim orphaned request operations while an open operation job matches
    /// neither these lanes nor `elsewhere`.
    pub fn with_reclaim(mut self, elsewhere: Vec<LaneSpec>) -> Self {
        self.elsewhere = Some(elsewhere);
        self
    }

    /// Run a housekeeping turn `every` after a turn that did nothing.
    pub fn with_housekeeping(mut self, every: Duration) -> Self {
        self.housekeeping = Some((every, Instant::now()));
        self
    }

    /// Resolves when a wake arrives or the next lane, horizon read, reclaim or
    /// housekeeping turn is due.
    pub async fn ready(&self) {
        let mut deadline = self.schedule.deadline();
        for at in [self.reclaim_at, self.housekeeping.map(|(_, at)| at)] {
            deadline = at.map_or(deadline, |at| deadline.min(at));
        }
        tokio::select! {
            () = self.wakes.notified() => (),
            () = sleep_until(deadline) => (),
        }
    }

    pub(crate) fn next(&mut self) -> Pass {
        let now = Instant::now();
        let wakes = self.wakes.take();
        self.schedule.set_subscribed(wakes.subscribed, now);
        let woken = self
            .specs
            .iter()
            .map(|spec| wakes.kinds.contains(spec.kind));
        for (lane, _) in woken.enumerate().filter(|(_, woken)| *woken) {
            self.schedule.wake(lane, now);
        }
        if wakes.sweep {
            return Pass::Sweep;
        }
        let due = self.schedule.due(now);
        if !due.is_empty() {
            Pass::Lanes(due)
        } else if self.reclaim_at.is_some_and(|at| at <= now) {
            Pass::Reclaim
        } else if self.schedule.probe_due(now) {
            Pass::Probe
        } else {
            Pass::Idle
        }
    }

    pub(crate) fn record(&mut self, lane: usize, outcome: Outcome) {
        self.schedule.record(lane, outcome, Instant::now());
    }

    /// Record a sweep or turn that covered `lanes` (every lane for a sweep).
    pub fn record_turn(&mut self, turn: &Turn, outcome: Outcome) {
        let now = Instant::now();
        let lanes = match turn {
            Turn::All => (0..self.specs.len()).collect(),
            Turn::Lanes(lanes) => lanes.clone(),
        };
        for lane in lanes {
            self.schedule.record(lane, outcome, now);
        }
        if let Some((every, at)) = &mut self.housekeeping {
            *at = match outcome {
                Outcome::Worked => now,
                Outcome::Empty | Outcome::Failed => now + *every,
            };
        }
    }

    /// The reclaim ran: read the horizon again to see whether it must repeat.
    pub(crate) fn record_reclaim(&mut self) {
        let now = Instant::now();
        self.reclaim_at = None;
        self.last_reclaim = Some(now);
        self.schedule.probe_soon(now);
    }

    /// Read when each lane next falls due and schedule it.
    pub(crate) async fn probe(&mut self, horizon: &impl Horizon) -> Result<(), Error> {
        let kinds: Vec<&str> = self.specs.iter().map(|spec| spec.kind).collect();
        let now = Instant::now();
        match horizon.open_jobs(&kinds).await {
            Ok(jobs) => {
                self.schedule_probe(&jobs, now);
                Ok(())
            }
            Err(error) => {
                self.schedule.probe_failed(now);
                Err(error)
            }
        }
    }

    /// The next turn of a worker that keeps housekeeping, after any horizon read
    /// that is due; `None` while nothing is due.
    pub async fn due_turn(&mut self, horizon: &impl Horizon) -> Result<Option<Turn>, Error> {
        match self.next() {
            Pass::Sweep => return Ok(Some(Turn::All)),
            Pass::Lanes(due) => return Ok(Some(Turn::Lanes(due))),
            Pass::Probe => self.probe(horizon).await?,
            Pass::Reclaim | Pass::Idle => (),
        }
        let due = self
            .housekeeping
            .is_some_and(|(_, at)| at <= Instant::now());
        Ok(due.then(|| Turn::Lanes(Vec::new())))
    }

    fn schedule_probe(&mut self, jobs: &[OpenJobs], now: Instant) {
        let waits: Vec<_> = self.specs.iter().map(|spec| earliest(jobs, spec)).collect();
        let foreign = jobs.iter().any(|job| self.is_foreign(job));
        self.schedule.record_probe(&waits, now);
        if foreign && self.reclaim_at.is_none() {
            let next = self.last_reclaim.map_or(now, |last| last + RECLAIM_GAP);
            self.reclaim_at = Some(next.max(now));
        }
    }

    /// An open operation job that no lane here or elsewhere runs: a request drives it.
    fn is_foreign(&self, job: &OpenJobs) -> bool {
        let runs = |spec: &LaneSpec| spec.runs(&job.kind, job.method.as_deref());
        job.kind == "operation"
            && !self.specs.iter().any(runs)
            && self
                .elsewhere
                .as_ref()
                .is_some_and(|other| !other.iter().any(runs))
    }
}

/// How long until the earliest open job that `spec` runs can be claimed.
fn earliest(jobs: &[OpenJobs], spec: &LaneSpec) -> Option<Duration> {
    let runs = |job: &&OpenJobs| spec.runs(&job.kind, job.method.as_deref());
    jobs.iter().filter(runs).map(|job| job.wait).min()
}
