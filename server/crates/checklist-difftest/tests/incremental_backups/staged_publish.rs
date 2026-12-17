//! Chunked proof-order staging (recovery-exclusive) + crash/abort + B1 security tests.
use crate::gear::{FixtureDump, Gear, run_generation, start_backup};
use checklist_object_delta::incremental::stage_publish_proof_order;
use checklist_object_recovery::backups::CaptureFiles;
use checklist_store_runtime::backup_records::BackupRecords;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

const TICKET: &str = "cl704-staged";

struct SeededObjects {
    obj_g0: Uuid,
    g0_order: i64,
    obj_prev: Uuid,
    prev_gen: Uuid,
    obj_pre: Uuid,
    obj_cap: Uuid,
}

pub(crate) async fn staged_publish_and_abort_cleanup() {
    let g = Gear::new().await;
    let service = g.service();
    let s = seed_committed_and_uncommitted(&g, &service).await;
    let objs = [s.obj_prev, s.obj_pre, s.obj_cap];
    let (op_abort, staged) = materialize_and_verify_staged(&g, &service, s.g0_order, objs).await;
    verify_partial_staging_resume(&g, op_abort, s.obj_cap, staged).await;
    poison_generation_details(&g.f.pool, op_abort, s.g0_order).await;
    assert_abort_preserves_g0_and_prev_backup(
        &g,
        op_abort,
        (s.obj_g0, s.g0_order),
        (s.obj_prev, s.prev_gen),
        (s.obj_pre, s.obj_cap),
    )
    .await;
    assert_next_generation_publishes_monotonically(&g, &service, staged, objs).await;
}

async fn seed_committed_and_uncommitted(g: &Gear, service: &BackupRecords) -> SeededObjects {
    g.seed_ticket(TICKET).await;
    let (obj_g0, g0_order) = seed_committed_g0(g, service).await;
    let (obj_prev, prev_gen) = seed_earlier_incomplete_sealed(g, service).await;
    let (obj_pre, obj_cap) = seed_presealed_and_capture_objects(g).await;
    SeededObjects { obj_g0, g0_order, obj_prev, prev_gen, obj_pre, obj_cap }
}

async fn seed_committed_g0(g: &Gear, service: &BackupRecords) -> (Uuid, i64) {
    let obj_g0 = g.seed_object(TICKET, b"committed-g0-object").await;
    let g0 = run_generation(g, service).await;
    let g0_order = generation_order(&g.f.pool, g0).await;
    assert_eq!(sealed_order(&g.f.pool, obj_g0).await, Some(g0_order));
    (obj_g0, g0_order)
}

async fn seed_presealed_and_capture_objects(g: &Gear) -> (Uuid, Uuid) {
    let obj_pre = g.seed_object(TICKET, b"presealed-null-backup").await;
    assert_eq!(g.capture.preseal_batch(64).await.unwrap().encrypted, 1);
    let obj_cap = g.seed_object(TICKET, b"capture-sealed-only").await;
    (obj_pre, obj_cap)
}

async fn seed_earlier_incomplete_sealed(g: &Gear, service: &BackupRecords) -> (Uuid, Uuid) {
    let obj = g.seed_object(TICKET, b"earlier-incomplete-sealed").await;
    let (op, _lease, _run) = start_backup(g, service).await;
    g.capture.begin(op).await.unwrap();
    let (db, mf) = (g.scratch.join(format!("db-{op}")), g.scratch.join(format!("mf-{op}")));
    let files = CaptureFiles { database: &db, manifest: &mf };
    let _verified = g.capture.materialize(op, files, &FixtureDump).await.unwrap();
    files.retire().await.unwrap();
    g.capture.abort(op).await.unwrap();
    // Simulate a row whose first_backup_id was written by an earlier incomplete capture.
    sqlx::query("UPDATE checklist.backup_sealed_objects SET first_backup_id=$1 WHERE object_id=$2")
        .bind(op.to_string())
        .bind(obj)
        .execute(&g.f.pool)
        .await
        .unwrap();
    (obj, op)
}

async fn materialize_and_verify_staged(
    g: &Gear,
    service: &BackupRecords,
    g0_order: i64,
    objs: [Uuid; 3],
) -> (Uuid, i64) {
    let (op, _lease, _run) = start_backup(g, service).await;
    g.capture.begin(op).await.unwrap();
    let (db, mf) = (g.scratch.join(format!("db-{op}")), g.scratch.join(format!("mf-{op}")));
    let files = CaptureFiles { database: &db, manifest: &mf };
    let _verified = g.capture.materialize(op, files, &FixtureDump).await.unwrap();
    files.retire().await.unwrap();
    let staged = sealed_order(&g.f.pool, objs[0]).await.expect("staged order stamped");
    assert!(staged > g0_order);
    assert_orders(&g.f.pool, objs, Some(staged)).await;
    (op, staged)
}

async fn verify_partial_staging_resume(g: &Gear, op: Uuid, obj: Uuid, staged: i64) {
    sqlx::query("UPDATE checklist.backup_sealed_objects SET first_proof_order=NULL WHERE object_id=$1")
        .bind(obj)
        .execute(&g.f.pool)
        .await
        .unwrap();
    let mut conn = g.f.pool.acquire().await.unwrap();
    let rerun = stage_publish_proof_order(
        &mut conn,
        g.f.store.identity().incarnation,
        &op.to_string(),
    )
    .await
    .unwrap();
    assert_eq!(rerun, Some(staged));
    assert_eq!(sealed_order(&g.f.pool, obj).await, Some(staged));
}

async fn poison_generation_details(pool: &PgPool, op: Uuid, g0_order: i64) {
    // B1 security check: poisoning backup_generations.details with committed g0_order
    // must have zero effect on abort or publish.
    sqlx::query("UPDATE checklist.backup_generations SET details=$2 WHERE id=$1")
        .bind(op.to_string())
        .bind(json!({"staged_proof_order": g0_order}))
        .execute(pool)
        .await
        .unwrap();
}

async fn assert_orders(pool: &PgPool, objs: [Uuid; 3], expected: Option<i64>) {
    for id in objs {
        assert_eq!(sealed_order(pool, id).await, expected);
    }
}

async fn assert_abort_preserves_g0_and_prev_backup(
    g: &Gear,
    op_abort: Uuid,
    (obj_g0, g0_order): (Uuid, i64),
    (obj_prev, prev_gen): (Uuid, Uuid),
    (obj_pre, obj_cap): (Uuid, Uuid),
) {
    g.capture.abort(op_abort).await.unwrap();
    assert_eq!(sealed_order(&g.f.pool, obj_g0).await, Some(g0_order));
    assert_eq!(sealed_order(&g.f.pool, obj_prev).await, None);
    assert_eq!(sealed_first_backup(&g.f.pool, obj_prev).await, Some(prev_gen.to_string()));
    assert_cleared_without_backup(&g.f.pool, obj_pre).await;
    assert_cleared_without_backup(&g.f.pool, obj_cap).await;
}

async fn assert_cleared_without_backup(pool: &PgPool, obj: Uuid) {
    assert_eq!(sealed_order(pool, obj).await, None);
    assert_eq!(sealed_first_backup(pool, obj).await, None);
}

async fn assert_next_generation_publishes_monotonically(
    g: &Gear,
    service: &BackupRecords,
    aborted_order: i64,
    objs: [Uuid; 3],
) {
    let g_ok = run_generation(g, service).await;
    let final_order = generation_order(&g.f.pool, g_ok).await;
    assert!(final_order > aborted_order);
    assert_orders(&g.f.pool, objs, Some(final_order)).await;
}

async fn generation_order(pool: &PgPool, generation: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT cleanup_proof_order FROM checklist.backup_generations
         WHERE id = $1 AND state = 'complete'",
    )
    .bind(generation.to_string())
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn sealed_order(pool: &PgPool, object_id: Uuid) -> Option<i64> {
    sqlx::query_scalar(
        "SELECT first_proof_order FROM checklist.backup_sealed_objects WHERE object_id = $1",
    )
    .bind(object_id)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn sealed_first_backup(pool: &PgPool, object_id: Uuid) -> Option<String> {
    sqlx::query_scalar(
        "SELECT first_backup_id::text FROM checklist.backup_sealed_objects WHERE object_id = $1",
    )
    .bind(object_id)
    .fetch_one(pool)
    .await
    .unwrap()
}
