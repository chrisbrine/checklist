use super::{Fixture, PROJECT, seed_project};
use checklist_store_admission::queues::{Job, WorkerLane, enqueue_job};
use checklist_store_core::postgres::open_evicting_pool;
use sqlx::{PgPool, postgres::PgConnectOptions};
use std::str::FromStr;
use std::time::Duration;
use tokio::time::{sleep, timeout};
use uuid::Uuid;

async fn enqueue_closed_job(pool: &PgPool, dedupe: &str, target: &str) {
    let mut tx = pool.begin().await.unwrap();
    enqueue_job(
        &mut tx,
        &Job {
            kind: "closed_evidence",
            dedupe_key: dedupe,
            project_id: Some(PROJECT),
            machine_id: None,
            target_id: target,
            target_generation: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn claim_returns_project_id_and_renew_defer_enforce_live_lease() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    enqueue_closed_job(&fx.pool, "cl1007-job-1", "missing-ticket").await;
    let lane = WorkerLane {
        kind: "closed_evidence",
        machine_id: None,
        owner: Uuid::new_v4(),
    };
    let mut lease = fx
        .store
        .claim_jobs(&lane, 1)
        .await
        .unwrap()
        .pop()
        .expect("claimed lease");
    assert_eq!(lease.project_id.as_deref(), Some(PROJECT));
    let before = lease.deadline;
    sleep(Duration::from_millis(20)).await;
    fx.store.renew_job(&mut lease).await.unwrap();
    assert!(lease.deadline > before);

    fx.store.defer_job(&lease).await.unwrap();
    let (state, attempts): (String, i32) =
        sqlx::query_as("SELECT state, attempt_count FROM checklist.worker_jobs WHERE id = $1")
            .bind(lease.id())
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!((state.as_str(), attempts), ("ready", 0));
    assert_eq!(
        fx.store.renew_job(&mut lease).await.unwrap_err().code(),
        "LEASE_LOST"
    );
    assert_eq!(
        fx.store.defer_job(&lease).await.unwrap_err().code(),
        "LEASE_LOST"
    );

    sqlx::query("UPDATE checklist.worker_jobs SET available_at = clock_timestamp() WHERE id = $1")
        .bind(lease.id())
        .execute(&fx.pool)
        .await
        .unwrap();
    assert!(fx.store.closed_evidence_turn(Uuid::new_v4()).await.unwrap());
    let final_state: String =
        sqlx::query_scalar("SELECT state FROM checklist.worker_jobs WHERE id = $1")
            .bind(lease.id())
            .fetch_one(&fx.pool)
            .await
            .unwrap();
    assert_eq!(final_state, "complete");
}

async fn sweep_revision(pool: &PgPool) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.internal_receipts
         WHERE id = 'ticket-retention-sweep'",
    )
    .fetch_optional(pool)
    .await
    .unwrap()
}

async fn seed_due_done_ticket(pool: &PgPool, project: &str, id: &str, key: &str) {
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
            created_at,updated_at,closed_at,close_activity_at)
         VALUES ($1,$2,$3,1,'ep-1','st-done','Due ticket','ready',
            clock_timestamp()-interval '2 hours',clock_timestamp()-interval '2 hours',
            clock_timestamp()-interval '2 hours',clock_timestamp()-interval '2 hours')",
    )
    .bind(project)
    .bind(id)
    .bind(key)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn idle_retention_sweep_avoids_internal_receipts_writes_and_sweeps_empty_projects() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    for idx in 1..=24 {
        seed_project(
            &fx.pool,
            &format!("z-empty-{idx:03}"),
            &format!("E{idx:02}"),
        )
        .await;
    }
    for _ in 0..3 {
        fx.store.retention_scan_turn().await.unwrap();
    }
    assert_eq!(sweep_revision(&fx.pool).await, None);

    seed_due_done_ticket(&fx.pool, "z-empty-024", "t-due-24", "E24-1").await;
    fx.store.retention_scan_turn().await.unwrap();
    let handled: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.storage_jobs
         WHERE project_id = 'z-empty-024' AND task_id = 't-due-24'
           AND kind = 'ticket_object_delete' AND cause = 'done_evidence')",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert!(handled);

    fx.store.retention_scan_turn().await.unwrap();
    let settled = sweep_revision(&fx.pool).await.expect("persisted sweep");
    for _ in 0..4 {
        fx.store.retention_scan_turn().await.unwrap();
    }
    assert_eq!(sweep_revision(&fx.pool).await, Some(settled));
}

#[tokio::test]
async fn secondary_evicting_pool_retires_burst_connections_while_keeping_held_guard() {
    let Some(fx) = Fixture::open().await else {
        return;
    };
    let options = PgConnectOptions::from_str(&fx.url).unwrap();
    let pool = open_evicting_pool(options, 9, Duration::from_secs(5), Duration::from_secs(1));
    assert_eq!(pool.options().get_acquire_timeout(), Duration::from_secs(5));
    assert_eq!(
        pool.options().get_idle_timeout(),
        Some(Duration::from_secs(1))
    );

    let mut guard = pool.acquire().await.unwrap();
    let guard_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *guard)
        .await
        .unwrap();
    let mut burst = Vec::new();
    for _ in 0..5 {
        let mut conn = pool.acquire().await.unwrap();
        sqlx::query("SELECT 1").execute(&mut *conn).await.unwrap();
        burst.push(conn);
    }
    assert_eq!(pool.size(), 6);
    drop(burst);

    timeout(Duration::from_secs(5), drain_pool_to(pool.as_ref(), 3))
        .await
        .expect("evicting secondary pool did not shed burst connections under serial probes");

    let still_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *guard)
        .await
        .unwrap();
    assert_eq!(still_pid, guard_pid);
    drop(guard);
    pool.close().await;
}

async fn drain_pool_to(pool: &PgPool, target: u32) {
    while pool.size() > target {
        sqlx::query("SELECT 1").execute(pool).await.unwrap();
        sleep(Duration::from_millis(15)).await;
    }
}
