//! Durable rows recover every due job without duplicate effects or starvation:
//! enqueue during sleep, future availability, retries, lease expiry, a lost
//! notification, a listener disconnect, a restart, several workers and other queues.
//! Timing is the production timing divided by ten (support::FAST).

use super::identity_fixture::Fixture;
use super::support::{
    MS, Seen, claim, enqueue, enqueue_silently, eventually, job_state, start, within,
};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, atomic::Ordering};
use std::time::Duration;
use tokio::time::{Instant, sleep};

const SECOND: Duration = Duration::from_secs(1);

fn always(_: &checklist_store_runtime::queues::Lease) -> bool {
    true
}

/// Let an idle worker back off to its longest fallback gap.
async fn idle() {
    sleep(8 * SECOND).await;
}

async fn claimed(seen: &super::support::Seen, target: &str, limit: Duration) -> Instant {
    eventually(limit, || async { seen.claimed_at(target).is_some() }).await;
    seen.claimed_at(target).unwrap()
}

pub(crate) async fn an_enqueue_during_sleep_wakes_its_lane_at_once() {
    let f = Fixture::new().await;
    let (seen, _worker) = start(&f, &["s_sleep"], always).await;
    idle().await;
    let before = seen.claims.load(Ordering::Relaxed);
    let sent = Instant::now();
    let target = enqueue(&f, "s_sleep").await;
    let latency = claimed(&seen, &target, 2 * SECOND).await - sent;
    println!("enqueue during sleep: claimed after {latency:?}; idle claims {before}");
    assert!(latency < 300 * MS, "{latency:?}");
    assert!(
        before <= 1,
        "an idle worker read the horizon instead of claiming: {before}"
    );
}

pub(crate) async fn future_jobs_and_retries_are_claimed_when_due() {
    let f = Fixture::new().await;
    let failed = Arc::new(Mutex::new(BTreeSet::new()));
    let first_fails = {
        let failed = failed.clone();
        move |lease: &checklist_store_runtime::queues::Lease| {
            !failed.lock().unwrap().insert(lease.target_id.clone())
        }
    };
    let (seen, _worker) = start(&f, &["s_later"], first_fails).await;
    idle().await;
    let target = super::support::enqueue_at(&f, "s_later", 4 * SECOND).await;
    let set = Instant::now();
    let first = claimed(&seen, &target, 6 * SECOND).await - set;
    println!("future availability 4 s: first claim after {first:?}");
    assert!(first >= 3900 * MS && first < 4600 * MS, "{first:?}");
    let first_at = seen.claimed_at(&target).unwrap();
    eventually(3 * SECOND, || async {
        job_state(&f, &target).await.0 == "complete"
    })
    .await;
    let retry = seen.claimed_at(&target).unwrap() - first_at;
    println!("safe retry after 1 s: claimed again after {retry:?}");
    assert!(retry >= 900 * MS && retry < 1600 * MS, "{retry:?}");
    assert_eq!(
        job_state(&f, &target).await.1,
        2,
        "one retry, one completion"
    );
}

pub(crate) async fn an_orphaned_lease_is_claimed_when_it_expires() {
    let f = Fixture::new().await;
    let target = enqueue(&f, "s_lease").await;
    let dead = claim(&f.store, "s_lease")
        .await
        .expect("a worker that then stops");
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()+interval '2 seconds'
         WHERE target_id=$1",
    )
    .bind(&target)
    .execute(&f.pool)
    .await
    .unwrap();
    let set = Instant::now();
    let (seen, _worker) = start(&f, &["s_lease"], always).await;
    let expiry = claimed(&seen, &target, 4 * SECOND).await - set;
    println!("orphaned lease ending in 2 s: claimed after {expiry:?}");
    assert!(expiry >= 1900 * MS && expiry < 2600 * MS, "{expiry:?}");
    let stale = f.store.complete_job(&dead).await;
    assert!(
        matches!(stale, Err(checklist_store_core::Error::LeaseLost)),
        "{stale:?}"
    );
    assert_eq!(seen.targets(), vec![target], "one effect");
}

pub(crate) async fn a_lost_notification_is_recovered_by_the_fallback() {
    let f = Fixture::new().await;
    let (seen, _worker) = start(&f, &["s_lost"], always).await;
    idle().await;
    let sent = Instant::now();
    let target = enqueue_silently(&f, "s_lost").await;
    let latency = claimed(&seen, &target, 8 * SECOND).await - sent;
    println!("lost notification: claimed by the fallback after {latency:?}");
    assert!(latency > 200 * MS && latency <= 6500 * MS, "{latency:?}");
}

pub(crate) async fn a_listener_disconnect_sweeps_every_lane() {
    let f = Fixture::new().await;
    let (seen, _worker) = start(&f, &["s_drop"], always).await;
    idle().await;
    let target = enqueue_silently(&f, "s_drop").await;
    let sent = Instant::now();
    let ended: Vec<bool> = sqlx::query_scalar(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
         WHERE datname=current_database() AND pid<>pg_backend_pid() AND query LIKE 'LISTEN %'",
    )
    .fetch_all(&f.pool)
    .await
    .unwrap();
    assert!(
        !ended.is_empty() && ended.iter().all(|ended| *ended),
        "{ended:?}"
    );
    let latency = claimed(&seen, &target, 4 * SECOND).await - sent;
    println!("listener disconnect: sweep claimed a silent job after {latency:?}");
    assert!(latency < 2 * SECOND, "{latency:?}");
}

pub(crate) async fn a_restarted_worker_resumes_due_and_orphaned_work() {
    let f = Fixture::new().await;
    let orphan = enqueue(&f, "s_restart").await;
    let _dead = claim_target(&f, &orphan).await;
    let waiting = enqueue_batch(&f, "s_restart", 3).await;
    let started = Instant::now();
    let (seen, worker) = start(&f, &["s_restart"], always).await;
    for target in &waiting {
        let latency = claimed(&seen, target, 2 * SECOND).await - started;
        assert!(latency < SECOND, "{latency:?}");
    }
    let expiry = claimed(&seen, &orphan, 4 * SECOND).await - started;
    assert!(within(expiry, 1400 * MS, 2200 * MS), "{expiry:?}");
    drop(worker);
    queued_while_down_is_claimed_at_restart(&f, expiry).await;
}

async fn queued_while_down_is_claimed_at_restart(f: &Fixture, expiry: Duration) {
    let during = enqueue(f, "s_restart").await;
    let restarted = Instant::now();
    let (again, _worker) = start(f, &["s_restart"], always).await;
    let latency = claimed(&again, &during, 2 * SECOND).await - restarted;
    println!("restart: queued work claimed after {latency:?}, orphan at {expiry:?}");
    assert!(latency < SECOND, "{latency:?}");
}

/// Commit `count` ready jobs of `kind` in one transaction.
async fn enqueue_batch(f: &Fixture, kind: &str, count: usize) -> Vec<String> {
    let mut tx = f.pool.begin().await.unwrap();
    let mut targets = Vec::new();
    for _ in 0..count {
        let target = uuid::Uuid::new_v4().to_string();
        let job = super::support::job(kind, &target);
        checklist_store_runtime::queues::enqueue_job(&mut tx, &job)
            .await
            .unwrap();
        targets.push(target);
    }
    tx.commit().await.unwrap();
    targets
}

async fn claim_target(f: &Fixture, target: &str) -> checklist_store_runtime::queues::Lease {
    let lease = claim(&f.store, "s_restart").await.expect("orphan lease");
    assert_eq!(lease.target_id, target);
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()+interval '1.5 seconds'
         WHERE target_id=$1",
    )
    .bind(target)
    .execute(&f.pool)
    .await
    .unwrap();
    lease
}

pub(crate) async fn workers_share_a_lane_without_duplicate_effects() {
    let f = Fixture::new().await;
    let (first, _a) = start(&f, &["s_shared"], always).await;
    let (second, _b) = start(&f, &["s_shared"], always).await;
    sleep(SECOND).await;
    let all = enqueue_bursts(&f).await;
    let done = || async { first.targets().len() + second.targets().len() >= all.len() };
    eventually(10 * SECOND, done).await;
    assert_each_ran_once(&first, &second, &all);
}

/// Four rounds of one 10-job transaction and 10 single commits.
async fn enqueue_bursts(f: &Fixture) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    for round in 0..4 {
        all.extend(enqueue_batch(f, "s_shared", 10).await);
        for _ in 0..10 {
            all.insert(enqueue(f, "s_shared").await);
        }
        sleep(50 * MS * round).await;
    }
    all
}

fn assert_each_ran_once(first: &Seen, second: &Seen, all: &BTreeSet<String>) {
    let (a, b) = (first.targets(), second.targets());
    let effects: BTreeSet<_> = a.iter().chain(&b).cloned().collect();
    println!(
        "two workers: {} and {} effects of {}",
        a.len(),
        b.len(),
        all.len()
    );
    assert_eq!(a.len() + b.len(), all.len(), "no job ran twice");
    assert_eq!(&effects, all, "every job ran");
}

pub(crate) async fn other_queues_do_not_wake_a_lane() {
    let f = Fixture::new().await;
    let (mine, _worker) = start(&f, &["s_mine"], always).await;
    sleep(2 * SECOND).await;
    let before = mine.claims.load(Ordering::Relaxed);
    for _ in 0..30 {
        enqueue(&f, "s_other").await;
        sleep(40 * MS).await;
    }
    sleep(500 * MS).await;
    let after = mine.claims.load(Ordering::Relaxed);
    println!(
        "30 jobs of another queue: {} claim calls in this lane",
        after - before
    );
    assert_eq!(after, before, "other queues cause no claim");
    let target = enqueue(&f, "s_mine").await;
    claimed(&mine, &target, SECOND).await;
}
