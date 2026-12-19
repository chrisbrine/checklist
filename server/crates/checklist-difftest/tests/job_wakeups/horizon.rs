//! The horizon read: when each lane's open jobs fall due, and which lane runs an
//! operation job. The claim keeps its order and lease fence.

use super::identity_fixture::{Fixture, OWNER_PRINCIPAL};
use super::support::{MS, claim, enqueue, lane, within};
use checklist_store_admission::queues::{LaneSpec, OpenJobs, queue_operation};
use checklist_store_runtime::production::{Horizon, private_operation_lane};
use checklist_store_runtime::{base::fixture, queues::Lease};
use std::time::Duration;
use uuid::Uuid;

const SECOND: Duration = Duration::from_secs(1);

fn wait_of(jobs: &[OpenJobs], kind: &str) -> Option<Duration> {
    jobs.iter().find(|job| job.kind == kind).map(|job| job.wait)
}

const KINDS: [&str; 4] = ["h_ready", "h_leased", "h_deferred", "h_done"];

pub(crate) async fn the_horizon_reads_ready_retry_and_lease_times() {
    let f = Fixture::new().await;
    let _held = seed_horizon(&f).await;
    let jobs = f.store.open_jobs(&KINDS).await.unwrap();
    assert_waits(&jobs);
    let other = f.store.open_jobs(&["h_other"]).await.unwrap();
    assert!(other.is_empty(), "the read covers only the kinds asked for");
}

/// One ready, one leased, one deferred and one complete job; returns the lease.
async fn seed_horizon(f: &Fixture) -> Lease {
    for kind in KINDS {
        enqueue(f, kind).await;
    }
    let held = claim(&f.store, "h_leased").await.expect("leased job");
    let deferred = claim(&f.store, "h_deferred").await.expect("deferred job");
    f.store.defer_job(&deferred).await.unwrap();
    let done = claim(&f.store, "h_done").await.expect("finished job");
    f.store.complete_job(&done).await.unwrap();
    held
}

fn assert_waits(jobs: &[OpenJobs]) {
    assert_eq!(wait_of(jobs, "h_ready"), Some(Duration::ZERO));
    let leased = wait_of(jobs, "h_leased").expect("a lease ends");
    assert!(within(leased, 25 * SECOND, 30 * SECOND), "{leased:?}");
    let deferred = wait_of(jobs, "h_deferred").expect("a deferral ends");
    assert!(within(deferred, SECOND, 2 * SECOND), "{deferred:?}");
    assert_eq!(wait_of(jobs, "h_done"), None, "complete jobs are not open");
}

async fn queued(f: &Fixture, method: &str) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(include_str!("queued_operation.sql"))
        .bind(id)
        .bind(method)
        .bind(Uuid::new_v4().to_string())
        .bind(OWNER_PRINCIPAL)
        .bind(Uuid::new_v4().to_string())
        .execute(&f.pool)
        .await
        .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    queue_operation(&mut tx, id, None).await.unwrap();
    tx.commit().await.unwrap();
    id
}

pub(crate) async fn operation_jobs_route_to_the_lane_of_their_method() {
    let f = Fixture::new().await;
    let private = queued(&f, "backup_create").await;
    let ordinary = queued(&f, "task_purge").await;
    let request = queued(&f, "batch_review_record").await;
    let jobs = f.store.open_jobs(&["operation"]).await.unwrap();
    let methods: Vec<_> = jobs
        .iter()
        .filter_map(|job| job.method.as_deref())
        .collect();
    for method in ["backup_create", "task_purge", "batch_review_record"] {
        assert!(methods.contains(&method), "{methods:?}");
    }
    let ordinary_lane = LaneSpec::operations(vec!["task_purge"]);
    let runs = |spec: &LaneSpec, method| spec.runs("operation", Some(method));
    assert!(runs(&private_operation_lane(), "backup_create"));
    assert!(!runs(&private_operation_lane(), "task_purge"));
    assert!(runs(&ordinary_lane, "task_purge") && !runs(&ordinary_lane, "batch_review_record"));
    assert!(!LaneSpec::kind("closed_evidence").runs("operation", Some("task_purge")));
    let admission = fixture::admission(&f.store);
    let claimed = admission
        .claim_operation_jobs(Uuid::new_v4(), &["task_purge"], 3)
        .await
        .unwrap();
    let targets: Vec<_> = claimed
        .iter()
        .map(|lease| lease.target_id.clone())
        .collect();
    assert_eq!(
        targets,
        vec![ordinary.to_string()],
        "a lane claims only its methods"
    );
    assert_ne!(private, request);
}

pub(crate) async fn claims_keep_their_order_and_fence() {
    let f = Fixture::new().await;
    claims_stay_oldest_first(&f).await;
    stale_leases_stay_fenced(&f).await;
}

async fn claims_stay_oldest_first(f: &Fixture) {
    let mut targets = Vec::new();
    for offset in [1, 3, 2] {
        let target = enqueue(f, "h_order").await;
        sqlx::query(
            "UPDATE checklist.worker_jobs SET available_at=clock_timestamp()-$2*interval '1 minute'
             WHERE target_id=$1",
        )
        .bind(&target)
        .bind(f64::from(offset))
        .execute(&f.pool)
        .await
        .unwrap();
        targets.push((offset, target));
    }
    targets.sort();
    let mut order = Vec::new();
    while let Some(lease) = claim(&f.store, "h_order").await {
        order.push(lease.target_id.clone());
        f.store.complete_job(&lease).await.unwrap();
    }
    let oldest_first: Vec<_> = targets
        .into_iter()
        .rev()
        .map(|(_, target)| target)
        .collect();
    assert_eq!(order, oldest_first, "claims stay oldest first");
}

async fn stale_leases_stay_fenced(f: &Fixture) {
    enqueue(f, "h_fence").await;
    let stale = claim(&f.store, "h_fence").await.expect("first lease");
    sqlx::query(
        "UPDATE checklist.worker_jobs SET lease_until=clock_timestamp() WHERE kind='h_fence'",
    )
    .execute(&f.pool)
    .await
    .unwrap();
    tokio::time::sleep(10 * MS).await;
    let live = f.store.claim_jobs(&lane("h_fence"), 1).await.unwrap().pop();
    assert!(live.is_some(), "an expired lease is claimed again");
    let refused = f.store.complete_job(&stale).await;
    assert!(
        matches!(refused, Err(checklist_store_core::Error::LeaseLost)),
        "{refused:?}"
    );
}
