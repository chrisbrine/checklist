//! Shared setup for the job wake tests: a migrated store, fixture jobs and a small
//! worker that claims through the production lane driver.

use super::identity_fixture::Fixture;
use checklist_store_runtime::{
    Store,
    production::{LaneDriver, Outcome, Timing, Turn},
    queues::{FailureDisposition, Job, LaneSpec, Lease, WorkerLane, enqueue_job},
};
use sqlx::{Connection, PgConnection, PgPool, postgres::PgPoolOptions};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;
use tokio::time::Instant;
use uuid::Uuid;

pub(crate) const MS: Duration = Duration::from_millis(1);

/// Production timing divided by ten, so a test sees many fallback periods.
pub(crate) const FAST: Timing = Timing {
    fallback_min: Duration::from_millis(500),
    fallback_max: Duration::from_secs(6),
    retry: Duration::from_millis(500),
    blocked: Duration::from_millis(100),
};

pub(crate) async fn pool(f: &Fixture, connections: u32) -> PgPool {
    PgPoolOptions::new()
        .max_connections(connections)
        .connect_with((*f.pool.connect_options()).clone())
        .await
        .expect("fixture pool")
}

/// Commit one ready job of `kind` and return its target.
pub(crate) async fn enqueue(f: &Fixture, kind: &str) -> String {
    let target = Uuid::new_v4().to_string();
    let mut tx = f.pool.begin().await.unwrap();
    enqueue_job(&mut tx, &job(kind, &target)).await.unwrap();
    tx.commit().await.unwrap();
    target
}

/// Commit one job of `kind` that becomes available after `delay`.
pub(crate) async fn enqueue_at(f: &Fixture, kind: &str, delay: Duration) -> String {
    let target = Uuid::new_v4().to_string();
    let mut tx = f.pool.begin().await.unwrap();
    enqueue_job(&mut tx, &job(kind, &target)).await.unwrap();
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=clock_timestamp()+$2*interval '1 second'
         WHERE target_id=$1",
    )
    .bind(&target)
    .bind(delay.as_secs_f64())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    target
}

pub(crate) fn job<'a>(kind: &'a str, target: &'a str) -> Job<'a> {
    Job {
        kind,
        dedupe_key: target,
        project_id: None,
        machine_id: None,
        target_id: target,
        target_generation: None,
    }
}

pub(crate) fn lane(kind: &str) -> WorkerLane<'_> {
    WorkerLane {
        kind,
        machine_id: None,
        owner: Uuid::new_v4(),
    }
}

pub(crate) async fn claim(store: &Store, kind: &str) -> Option<Lease> {
    store.claim_jobs(&lane(kind), 1).await.unwrap().pop()
}

pub(crate) fn driver(kinds: &[&'static str], listener: PgPool) -> LaneDriver {
    let specs = kinds.iter().map(|kind| LaneSpec::kind(kind)).collect();
    LaneDriver::spawn(specs, listener, FAST)
}

/// What one test worker claimed: every claim call, and each lease it got with
/// the time it got it.
#[derive(Default)]
pub(crate) struct Seen {
    pub(crate) claims: AtomicUsize,
    pub(crate) leases: Mutex<Vec<(String, Instant)>>,
}

impl Seen {
    pub(crate) fn targets(&self) -> Vec<String> {
        let leases = self.leases.lock().unwrap();
        leases.iter().map(|(target, _)| target.clone()).collect()
    }

    /// When the worker last got a lease of `target`.
    pub(crate) fn claimed_at(&self, target: &str) -> Option<Instant> {
        let leases = self.leases.lock().unwrap();
        leases
            .iter()
            .rev()
            .find(|(seen, _)| seen == target)
            .map(|(_, at)| *at)
    }
}

/// One lane worker on the production lane driver: claims due lanes one job at a
/// time, completes a job when `complete` says so and otherwise fails it for a
/// safe retry. Runs until its task is aborted.
pub(crate) async fn serve(
    store: Arc<Store>,
    kinds: Vec<&'static str>,
    mut lanes: LaneDriver,
    seen: Arc<Seen>,
    complete: impl Fn(&Lease) -> bool + Send + Sync + 'static,
) {
    loop {
        lanes.ready().await;
        let Some(turn) = lanes.due_turn(&*store).await.expect("horizon") else {
            continue;
        };
        let due = match &turn {
            Turn::All => (0..kinds.len()).collect(),
            Turn::Lanes(due) => due.clone(),
        };
        for index in due {
            let worked = run_one(&store, kinds[index], &seen, &complete).await;
            let outcome = outcome(worked);
            lanes.record_turn(&Turn::Lanes(vec![index]), outcome);
        }
    }
}

/// Whether `wait` lies in (`low`, `high`].
pub(crate) fn within(wait: Duration, low: Duration, high: Duration) -> bool {
    low < wait && wait <= high
}

/// A lane that claimed is claimed again; an empty one reads its next due time.
pub(crate) fn outcome(worked: bool) -> Outcome {
    match worked {
        true => Outcome::Worked,
        false => Outcome::Empty,
    }
}

async fn run_one(
    store: &Store,
    kind: &str,
    seen: &Seen,
    complete: &impl Fn(&Lease) -> bool,
) -> bool {
    seen.claims.fetch_add(1, Ordering::Relaxed);
    let Some(lease) = claim(store, kind).await else {
        return false;
    };
    seen.leases
        .lock()
        .unwrap()
        .push((lease.target_id.clone(), Instant::now()));
    match complete(&lease) {
        true => store.complete_job(&lease).await.unwrap(),
        false => store
            .fail_job(&lease, "FIXTURE_RETRY", FailureDisposition::SafeRetry)
            .await
            .unwrap(),
    }
    true
}

/// Start a worker on `kinds` with its own listener connection.
pub(crate) async fn start(
    f: &Fixture,
    kinds: &[&'static str],
    complete: impl Fn(&Lease) -> bool + Send + Sync + 'static,
) -> (Arc<Seen>, AbortOnDrop) {
    let seen = Arc::new(Seen::default());
    let lanes = driver(kinds, pool(f, 1).await);
    let task = tokio::spawn(serve(
        f.store.clone(),
        kinds.to_vec(),
        lanes,
        seen.clone(),
        complete,
    ));
    (seen, AbortOnDrop(task))
}

pub(crate) struct AbortOnDrop(pub tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Commit a ready job without firing triggers: its notification is lost.
pub(crate) async fn enqueue_silently(f: &Fixture, kind: &str) -> String {
    let mut db = PgConnection::connect_with(&f.pool.connect_options())
        .await
        .unwrap();
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut db)
        .await
        .unwrap();
    let target = Uuid::new_v4().to_string();
    let mut tx = db.begin().await.unwrap();
    enqueue_job(&mut tx, &job(kind, &target)).await.unwrap();
    tx.commit().await.unwrap();
    target
}

pub(crate) async fn job_state(f: &Fixture, target: &str) -> (String, i32) {
    sqlx::query_as("SELECT state, attempt_count FROM checklist.worker_jobs WHERE target_id=$1")
        .bind(target)
        .fetch_one(&f.pool)
        .await
        .unwrap()
}

/// Wait until `check` holds, or fail after `limit`.
pub(crate) async fn eventually<F: Future<Output = bool>>(
    limit: Duration,
    mut check: impl FnMut() -> F,
) {
    let deadline = tokio::time::Instant::now() + limit;
    while !check().await {
        assert!(
            tokio::time::Instant::now() < deadline,
            "condition not met within {limit:?}"
        );
        tokio::time::sleep(10 * MS).await;
    }
}
