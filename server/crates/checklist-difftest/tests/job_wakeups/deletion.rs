//! CL-767: a job parked at `available_at = 'infinity'` sleeps instead of backing off on
//! empty claims, and a queued media round deletion wakes as soon as the deletion ahead
//! of it ends, even when that head ends outside the worker that ran it (migration 070240).

use super::identity_fixture::{Fixture, OWNER_PRINCIPAL, PROJECT};
use super::support::{AbortOnDrop, FAST, MS, Seen, enqueue, eventually, outcome, pool, start};
use checklist_store_admission::queues::{JOB_READY_CHANNEL, LaneSpec, queue_operation};
use checklist_store_runtime::{
    Store,
    base::fixture,
    production::{Horizon, LaneDriver},
};
use sqlx::postgres::PgListener;
use std::sync::{Arc, atomic::Ordering};
use std::time::Duration;
use tokio::time::{Instant, sleep};
use uuid::Uuid;

const SECOND: Duration = Duration::from_secs(1);
const DELETE: &str = "media_round_delete";

async fn claimed(seen: &Seen, target: &str) -> Instant {
    eventually(4 * SECOND, || async { seen.claimed_at(target).is_some() }).await;
    seen.claimed_at(target).unwrap()
}

/// Park a ready job the way media_wait.rs parks a deletion behind an import.
async fn park(f: &Fixture, target: &str) {
    sqlx::query("UPDATE checklist.worker_jobs SET available_at='infinity' WHERE target_id=$1")
        .bind(target)
        .execute(&f.pool)
        .await
        .unwrap();
}

/// Unpark it the way assembly_media_import_complete does when the import ends.
async fn unpark(f: &Fixture, target: &str) {
    sqlx::query(
        "UPDATE checklist.worker_jobs SET available_at=clock_timestamp() WHERE target_id=$1",
    )
    .bind(target)
    .execute(&f.pool)
    .await
    .unwrap();
}

pub(crate) async fn a_parked_job_sleeps_until_it_is_unparked() {
    let f = Fixture::new().await;
    let target = enqueue(&f, "s_park").await;
    park(&f, &target).await;
    let open = f.store.open_jobs(&["s_park"]).await.unwrap();
    assert!(open.is_empty(), "a parked job has no due time: {open:?}");
    let (seen, _worker) = start(&f, &["s_park"], |_| true).await;
    sleep(SECOND).await;
    let before = seen.claims.load(Ordering::Relaxed);
    sleep(4 * SECOND).await;
    let idle = seen.claims.load(Ordering::Relaxed) - before;
    println!("parked job: {idle} claim calls in 4 s");
    assert_eq!(idle, 0, "a parked lane makes no claims");
    let unparked = Instant::now();
    unpark(&f, &target).await;
    let latency = claimed(&seen, &target).await - unparked;
    println!("unparked job claimed after {latency:?}");
    assert!(latency < 500 * MS, "{latency:?}");
}

async fn queued_deletion(f: &Fixture) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(include_str!("queued_deletion.sql"))
        .bind(id)
        .bind(PROJECT)
        .bind(Uuid::new_v4().to_string())
        .bind(OWNER_PRINCIPAL)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    queue_operation(&mut tx, id, Some(PROJECT)).await.unwrap();
    tx.commit().await.unwrap();
    id
}

/// A deletion lane worker like the production Deletions lane, without running jobs.
async fn start_deletions(f: &Fixture) -> (Arc<Seen>, AbortOnDrop) {
    let seen = Arc::new(Seen::default());
    let specs = vec![LaneSpec::operations(vec![DELETE])];
    let lanes = LaneDriver::spawn(specs, pool(f, 1).await, FAST);
    let task = tokio::spawn(serve_deletions(f.store.clone(), lanes, seen.clone()));
    (seen, AbortOnDrop(task))
}

async fn serve_deletions(store: Arc<Store>, mut lanes: LaneDriver, seen: Arc<Seen>) {
    loop {
        lanes.ready().await;
        let Some(turn) = lanes.due_turn(&*store).await.expect("horizon") else {
            continue;
        };
        let worked = claim_deletions(&store, &seen).await;
        lanes.record_turn(&turn, outcome(worked));
    }
}

async fn claim_deletions(store: &Store, seen: &Seen) -> bool {
    seen.claims.fetch_add(1, Ordering::Relaxed);
    let admission = fixture::admission(store);
    let leases = admission
        .claim_operation_jobs(Uuid::new_v4(), &[DELETE], 2)
        .await
        .unwrap();
    let now = Instant::now();
    let targets = leases.iter().map(|lease| (lease.target_id.clone(), now));
    seen.leases.lock().unwrap().extend(targets);
    !leases.is_empty()
}

async fn ready_listener(f: &Fixture) -> PgListener {
    let mut listener = PgListener::connect_with(&pool(f, 1).await).await.unwrap();
    listener.listen(JOB_READY_CHANNEL).await.unwrap();
    listener
}

/// End the head deletion outside any worker, as a cancellation or repair does.
async fn end_elsewhere(f: &Fixture, head: Uuid) {
    sqlx::query(
        "UPDATE checklist.operations SET state='succeeded',terminal_at=clock_timestamp(),
             revision=revision+1 WHERE id=$1",
    )
    .bind(head)
    .execute(&f.pool)
    .await
    .unwrap();
}

pub(crate) async fn a_deletion_follower_wakes_when_its_head_ends_elsewhere() {
    let f = Fixture::new().await;
    let head = queued_deletion(&f).await;
    let follower = queued_deletion(&f).await.to_string();
    let admission = fixture::admission(&f.store);
    let held = admission.claim_operation_jobs(Uuid::new_v4(), &[DELETE], 2);
    let held: Vec<_> = held
        .await
        .unwrap()
        .into_iter()
        .map(|l| l.target_id)
        .collect();
    assert_eq!(
        held,
        vec![head.to_string()],
        "the follower waits behind its head"
    );
    let (seen, _worker) = start_deletions(&f).await;
    sleep(8 * SECOND).await;
    let mut listener = ready_listener(&f).await;
    let ended = Instant::now();
    end_elsewhere(&f, head).await;
    let wake = tokio::time::timeout(SECOND, listener.recv()).await;
    let wake = wake.expect("a routed wake").expect("listener");
    assert_eq!(wake.payload(), "operation");
    let latency = claimed(&seen, &follower).await - ended;
    println!("follower claimed {latency:?} after its head ended elsewhere");
    assert!(latency < 500 * MS, "{latency:?}");
}
