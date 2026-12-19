//! Lane timing without a database: wakes, drains, horizon reads, backoff and fallback.

use super::{Outcome, Schedule, Timing};
use std::time::Duration;
use tokio::time::Instant;

const SECOND: Duration = Duration::from_secs(1);

fn schedule(lanes: usize) -> (Schedule, Instant) {
    let now = Instant::now();
    let mut schedule = Schedule::new(lanes, Timing::PRODUCTION, now);
    schedule.set_subscribed(true, now);
    (schedule, now)
}

#[test]
fn a_new_worker_reads_the_horizon_before_claiming() {
    let (schedule, now) = schedule(3);
    assert!(schedule.due(now).is_empty());
    assert!(schedule.probe_due(now));
    assert_eq!(schedule.deadline(), now);
}

#[test]
fn a_wake_claims_only_its_lane_and_drains_it() {
    let (mut schedule, now) = schedule(3);
    schedule.record_probe(&[None, None, None], now);
    schedule.wake(1, now);
    assert_eq!(schedule.due(now), vec![1]);
    schedule.record(1, Outcome::Worked, now);
    assert_eq!(
        schedule.due(now),
        vec![1],
        "a lane that worked is claimed again"
    );
    schedule.record(1, Outcome::Empty, now);
    assert!(schedule.due(now).is_empty());
    assert!(
        schedule.probe_due(now),
        "a drained lane reads its next due time"
    );
}

#[test]
fn the_horizon_schedules_future_jobs_and_lease_expiry_exactly() {
    let (mut schedule, now) = schedule(3);
    schedule.record_probe(&[Some(3 * SECOND), None, Some(SECOND / 2)], now);
    assert!(schedule.due(now).is_empty());
    assert_eq!(schedule.deadline(), now + SECOND / 2);
    assert_eq!(schedule.due(now + SECOND / 2), vec![2]);
    assert_eq!(schedule.due(now + 3 * SECOND), vec![0, 2]);
}

#[test]
fn an_idle_worker_backs_off_to_the_fallback_ceiling() {
    let (mut schedule, mut now) = schedule(2);
    let mut gaps = Vec::new();
    for _ in 0..6 {
        schedule.record_probe(&[None, None], now);
        let next = schedule.deadline();
        gaps.push((next - now).as_secs());
        now = next;
    }
    assert_eq!(gaps, vec![10, 20, 40, 60, 60, 60]);
    schedule.wake(0, now);
    schedule.record(0, Outcome::Worked, now);
    schedule.record(0, Outcome::Empty, now);
    schedule.record_probe(&[None, None], now);
    assert_eq!(
        schedule.deadline() - now,
        5 * SECOND,
        "activity resets the fallback"
    );
}

#[test]
fn without_the_listener_the_fallback_stays_short() {
    let (mut schedule, mut now) = schedule(1);
    for _ in 0..4 {
        schedule.record_probe(&[None], now);
        now = schedule.deadline();
    }
    schedule.set_subscribed(false, now);
    schedule.record_probe(&[None], now);
    assert_eq!(schedule.deadline() - now, 5 * SECOND);
}

#[test]
fn a_due_job_that_cannot_be_claimed_backs_off_instead_of_spinning() {
    let (mut schedule, mut now) = schedule(1);
    let mut delays = Vec::new();
    for _ in 0..8 {
        schedule.record(0, Outcome::Empty, now);
        schedule.record_probe(&[Some(Duration::ZERO)], now);
        let due = schedule.deadline().min(now + 120 * SECOND);
        delays.push((due - now).as_secs());
        now = due;
    }
    assert_eq!(delays, vec![1, 2, 4, 8, 16, 32, 60, 60]);
    schedule.wake(0, now);
    assert_eq!(
        schedule.due(now),
        vec![0],
        "a fresh notification claims at once"
    );
}

#[test]
fn a_refused_turn_retries_after_the_retry_delay_or_its_due_time() {
    let (mut schedule, now) = schedule(2);
    schedule.wake(0, now);
    schedule.record(0, Outcome::Failed, now);
    assert!(schedule.due(now).is_empty());
    assert!(schedule.probe_due(now));
    schedule.record_probe(&[Some(SECOND), None], now);
    assert_eq!(
        schedule.deadline(),
        now + SECOND,
        "the job's retry time comes first"
    );
    let (mut schedule, now) = self::schedule(1);
    schedule.record(0, Outcome::Failed, now);
    schedule.record_probe(&[None], now);
    assert_eq!(schedule.due(now + 5 * SECOND), vec![0]);
    schedule.probe_failed(now);
    assert!(!schedule.probe_due(now + 4 * SECOND));
}

#[test]
fn a_probe_never_delays_an_earlier_due_lane() {
    let (mut schedule, now) = schedule(1);
    schedule.wake(0, now);
    schedule.record_probe(&[Some(30 * SECOND)], now);
    assert_eq!(schedule.due(now), vec![0]);
    assert_eq!(Outcome::of::<()>(&Ok(true)), Outcome::Worked);
    assert_eq!(Outcome::of::<()>(&Ok(false)), Outcome::Empty);
    assert_eq!(Outcome::of(&Err(())), Outcome::Failed);
}
