use super::super::*;
use super::exhausted_capture::{
    assert_spools_retired, create_worker_gen_dir, expire_job_lease, idle_backup_worker,
    stage_capturing_barrier_and_spools, submit_owner_backup_create, verify_subsequent_backup,
};

pub(super) async fn capture_states(
    pool: &PgPool,
    wedged: Uuid,
) -> (String, String, String, String, Option<String>) {
    sqlx::query_as(
        "SELECT o.state, j.state, b.state, g.state, g.details->>'failure_code'
         FROM checklist.operations o
         JOIN checklist.worker_jobs j ON j.kind='operation' AND j.target_id=o.id::text
         JOIN checklist.backup_capture_barriers b ON b.backup_id=o.id::text
         JOIN checklist.backup_generations g ON g.id=o.id::text
         WHERE o.id=$1",
    )
    .bind(wedged)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn start_claimed_backup(
    slug: &str,
    payload: &[u8],
    reason: &str,
) -> (
    Gear,
    checklist_object_operations::backend::Locator,
    BackupRecords,
    Uuid,
) {
    let g = Gear::new().await;
    ticket(&g.f.pool, slug, 300).await;
    let (_, locator) = g.object(slug, payload).await;
    let (service, wedged) = submit_owner_backup_create(&g, reason).await;
    let claimed =
        g.f.store
            .claim_private_operation(Uuid::new_v4())
            .await
            .unwrap()
            .expect("initial claim");
    assert_eq!(claimed.id(), wedged);
    (g, locator, service, wedged)
}

async fn assert_abandoned_capture_aborted(g: &Gear, wedged: Uuid) {
    let row = capture_states(&g.f.pool, wedged).await;
    assert_eq!(
        (
            row.0.as_str(),
            row.1.as_str(),
            row.2.as_str(),
            row.3.as_str()
        ),
        ("failed", "complete", "aborted", "incomplete")
    );
    let unreleased: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.backup_capture_locators
         WHERE backup_id=$1 AND released_at IS NULL",
    )
    .bind(wedged.to_string())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(unreleased, 0);
}

pub(crate) async fn abandoned_failed_capture_recovers_and_unblocks_next_backup() {
    let payload = b"managed bytes after interrupted capture";
    let (g, locator, service, wedged) =
        start_claimed_backup("abandoned-capture", payload, "abandoned fixture").await;
    let (work, spools) = stage_capturing_barrier_and_spools(&g, wedged, &locator, payload).await;
    sqlx::query(
        "WITH ended AS (
             UPDATE checklist.operations
             SET state='failed', revision=revision+1, outcome_unknown=true,
                 interruption_code='OPERATION_INTERRUPTED', terminal_at=clock_timestamp(),
                 interruption_replay_until=clock_timestamp() + interval '30 days'
             WHERE id=$1
             RETURNING id::text AS target
         )
         UPDATE checklist.worker_jobs j
         SET state='complete', lease_owner=NULL, lease_until=NULL
         FROM ended
         WHERE j.kind='operation' AND j.target_id=ended.target",
    )
    .bind(wedged)
    .execute(&g.f.pool)
    .await
    .unwrap();
    let mut worker = idle_backup_worker(&g, &work);
    assert!(worker.turn(&g.f.store).await.unwrap());
    assert_spools_retired(&spools).await;
    assert_abandoned_capture_aborted(&g, wedged).await;
    verify_subsequent_backup(&g, &service).await;
}

pub(crate) async fn complete_capture_aborts_barrier_when_store_removal_interrupts_finish() {
    let payload = b"managed bytes during removal";
    let (g, _, service, wedged) =
        start_claimed_backup("removed-during-capture", payload, "removal race fixture").await;
    let (work, gen_dir) = create_worker_gen_dir(&g, "worker-removal-race", wedged).await;
    let db = gen_dir.join("database.pg");
    let manifest = gen_dir.join("manifest.json");
    g.capture.begin(wedged).await.unwrap();
    let writer = SnapshotFixture {
        primary: g.f.pool.clone(),
        expected: 1,
    };
    g.capture
        .materialize(
            wedged,
            CaptureFiles {
                database: &db,
                manifest: &manifest,
            },
            &writer,
        )
        .await
        .unwrap();
    expire_job_lease(&g.f.pool, wedged).await;
    sqlx::query("UPDATE checklist.store_removal_fence SET epoch = epoch + 1")
        .execute(&g.f.pool)
        .await
        .unwrap();
    let mut worker = idle_backup_worker(&g, &work);
    assert!(matches!(
        worker.turn(&g.f.store).await,
        Err(StoreError::Interrupted)
    ));
    assert_abandoned_capture_aborted(&g, wedged).await;
    verify_subsequent_backup(&g, &service).await;
}
