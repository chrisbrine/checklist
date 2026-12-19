//! Per-lane claim timing of one worker process. Pure state: the caller feeds it
//! wakes, claim outcomes and horizon reads, and sleeps until [`Schedule::deadline`].

use std::time::Duration;
use tokio::time::Instant;

/// How long lanes wait when nothing says work is due.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Timing {
    /// The first horizon read after activity; the gap doubles while idle.
    pub fallback_min: Duration,
    /// The longest gap between horizon reads while the wake listener is subscribed.
    pub fallback_max: Duration,
    /// The retry delay of a lane whose turn was refused.
    pub retry: Duration,
    /// The first delay of a lane whose due job it could not claim; it doubles.
    pub blocked: Duration,
}

impl Timing {
    pub const PRODUCTION: Self = Self {
        fallback_min: Duration::from_secs(5),
        fallback_max: Duration::from_secs(60),
        retry: Duration::from_secs(5),
        blocked: Duration::from_secs(1),
    };
}

/// What one lane turn found.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// It claimed a job: claim again at once until the lane is drained.
    Worked,
    /// It claimed nothing: read when the lane next falls due.
    Empty,
    /// It was refused: retry after the retry delay.
    Failed,
}

impl Outcome {
    pub fn of<E>(result: &Result<bool, E>) -> Self {
        match result {
            Ok(true) => Self::Worked,
            Ok(false) => Self::Empty,
            Err(_) => Self::Failed,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Lane {
    due: Option<Instant>,
    /// Consecutive turns that claimed nothing.
    empty: u32,
}

impl Lane {
    /// Fall due `wait` from now, or back off from `first` up to `max` when the
    /// lane just claimed nothing yet still reads due. True when work is due now.
    fn schedule(&mut self, wait: Duration, now: Instant, first: Duration, max: Duration) -> bool {
        let blocked = wait.is_zero() && self.empty > 0;
        let delay = match blocked {
            true => backoff(first, self.empty, max),
            false => wait,
        };
        let at = now + delay;
        self.due = Some(self.due.map_or(at, |due| due.min(at)));
        wait.is_zero() && !blocked
    }
}

#[derive(Debug)]
pub(super) struct Schedule {
    lanes: Vec<Lane>,
    timing: Timing,
    subscribed: bool,
    gap: Duration,
    probe_at: Instant,
    active: bool,
}

impl Schedule {
    /// A new worker reads the horizon at once; no lane is due before it.
    pub(super) fn new(lanes: usize, timing: Timing, now: Instant) -> Self {
        Self {
            lanes: vec![Lane::default(); lanes],
            timing,
            subscribed: false,
            gap: timing.fallback_min,
            probe_at: now,
            active: false,
        }
    }

    /// Whether the wake listener is subscribed. Without it, the horizon is read
    /// at least every `fallback_min`.
    pub(super) fn set_subscribed(&mut self, subscribed: bool, now: Instant) {
        self.subscribed = subscribed;
        if !subscribed {
            self.gap = self.timing.fallback_min;
            self.probe_at = self.probe_at.min(now + self.gap);
        }
    }

    /// A ready job of this lane committed: claim at once.
    pub(super) fn wake(&mut self, lane: usize, now: Instant) {
        if let Some(lane) = self.lanes.get_mut(lane) {
            *lane = Lane {
                due: Some(now),
                empty: 0,
            };
        }
    }

    /// The lanes due by `now`, in index order.
    pub(super) fn due(&self, now: Instant) -> Vec<usize> {
        let due = |lane: &Lane| lane.due.is_some_and(|due| due <= now);
        (0..self.lanes.len())
            .filter(|&lane| due(&self.lanes[lane]))
            .collect()
    }

    pub(super) fn record(&mut self, lane: usize, outcome: Outcome, now: Instant) {
        let Some(state) = self.lanes.get_mut(lane) else {
            return;
        };
        match outcome {
            Outcome::Worked => {
                *state = Lane {
                    due: Some(now),
                    empty: 0,
                };
                self.active = true;
            }
            Outcome::Empty => {
                state.due = None;
                state.empty = state.empty.saturating_add(1);
                self.probe_at = self.probe_at.min(now);
            }
            Outcome::Failed => {
                state.due = Some(now + self.timing.retry);
                self.probe_at = self.probe_at.min(now);
            }
        }
    }

    pub(super) fn probe_due(&self, now: Instant) -> bool {
        self.probe_at <= now
    }

    /// Read the horizon before the next wait.
    pub(super) fn probe_soon(&mut self, now: Instant) {
        self.probe_at = self.probe_at.min(now);
    }

    /// The horizon read was refused: read again after the retry delay.
    pub(super) fn probe_failed(&mut self, now: Instant) {
        self.probe_at = now + self.timing.retry;
    }

    /// Schedule each lane from a horizon read. `waits[lane]` is how long until
    /// its earliest open job can be claimed. A lane that just claimed nothing
    /// but still reads due (a lock, a gate or a race) backs off instead of spinning.
    pub(super) fn record_probe(&mut self, waits: &[Option<Duration>], now: Instant) {
        let (max, first) = (self.fallback_max(), self.timing.blocked);
        for (lane, wait) in self.lanes.iter_mut().zip(waits) {
            self.active |= wait.is_some_and(|wait| lane.schedule(wait, now, first, max));
        }
        self.gap = match std::mem::take(&mut self.active) {
            true => self.timing.fallback_min,
            false => (self.gap * 2).min(max),
        };
        self.probe_at = now + self.gap;
    }

    /// When the next lane or horizon read falls due.
    pub(super) fn deadline(&self) -> Instant {
        self.lanes
            .iter()
            .filter_map(|lane| lane.due)
            .fold(self.probe_at, Instant::min)
    }

    fn fallback_max(&self) -> Duration {
        match self.subscribed {
            true => self.timing.fallback_max,
            false => self.timing.fallback_min,
        }
    }
}

fn backoff(first: Duration, attempts: u32, max: Duration) -> Duration {
    first
        .saturating_mul(1 << attempts.saturating_sub(1).min(16))
        .min(max)
}
