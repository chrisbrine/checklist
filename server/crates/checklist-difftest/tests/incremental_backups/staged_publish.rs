//! Chunked proof-order staging before `finish_capture` + crash/abort rollback.
use crate::gear::{FixtureDump, Gear, run_generation, start_backup};
use checklist_object_delta::incremental::stage_publish_proof_order;
use checklist_object_recovery::backups::CaptureFiles;
use checklist_store_runtime::backup_records::BackupRecords;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

const TICKET: &str = "cl704-staged";

pub(crate) async fn staged_publish_and_abort_cleanup() {
    let g = Gear::new().await;
    g.seed_ticket(TICKET).await;
    let obj_pre = g.seed_object(TICKET, b"presealed-object-body").await;
    let obj_cap = g.seed_object(TICKET, b"capture-sealed-object-body").await;
    assert_eq!(g.capture.preseal_batch(64).await.unwrap().encrypted, 2);

    let service = g.service();
    let (op_abort, staged) = materialize_staged(&g, &service, obj_pre, obj_cap).await;
    assert_abort_clears_staged(&g, op_abort, obj_pre, obj_cap).await;
    assert_next_generation_publishes(&g, &service, staged, obj_pre, obj_cap).await;
}

async fn materialize_staged(
    g: &Gear,
    service: &BackupRecords,
    obj_pre: Uuid,
    obj_cap: Uuid,
) -> (Uuid, i64) {
    let (op, _lease, _run) = start_backup(g, service).await;
    g.capture.begin(op).await.unwrap();
    let (db, mf) = (
        g.scratch.join(format!("db-{op}")),
        g.scratch.join(format!("mf-{op}")),
    );
    let files = CaptureFiles { database: &db, manifest: &mf };
    let _verified = g.capture.materialize(op, files, &FixtureDump).await.unwrap();
    files.retire().await.unwrap();

    let staged = staged_order(&g.f.pool, op).await.expect("staged_proof_order set");
    assert!(staged > 0);
    assert_eq!(sealed_order(&g.f.pool, obj_pre).await, Some(staged));
    assert_eq!(sealed_order(&g.f.pool, obj_cap).await, Some(staged));

    let mut conn = g.f.pool.acquire().await.unwrap();
    let rerun = stage_publish_proof_order(
        &mut conn,
        g.f.store.identity().incarnation,
        &op.to_string(),
    )
    .await
    .unwrap();
    assert_eq!(rerun, staged);
    (op, staged)
}

async fn assert_abort_clears_staged(g: &Gear, op_abort: Uuid, obj_pre: Uuid, obj_cap: Uuid) {
    g.capture.abort(op_abort).await.unwrap();
    assert_eq!(staged_order(&g.f.pool, op_abort).await, None);
    for id in [obj_pre, obj_cap] {
        assert_eq!(sealed_order(&g.f.pool, id).await, None);
        assert_eq!(sealed_first_backup(&g.f.pool, id).await, None);
    }
}

async fn assert_next_generation_publishes(
    g: &Gear,
    service: &BackupRecords,
    aborted_order: i64,
    obj_pre: Uuid,
    obj_cap: Uuid,
) {
    let g_ok = run_generation(g, service).await;
    assert_eq!(staged_order(&g.f.pool, g_ok).await, None);
    let final_order: i64 = sqlx::query_scalar(
        "SELECT cleanup_proof_order FROM checklist.backup_generations
         WHERE id = $1 AND state = 'complete'",
    )
    .bind(g_ok.to_string())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert!(final_order > aborted_order);
    for id in [obj_pre, obj_cap] {
        assert_eq!(sealed_order(&g.f.pool, id).await, Some(final_order));
    }
}

async fn staged_order(pool: &PgPool, generation: Uuid) -> Option<i64> {
    let details: Value = sqlx::query_scalar(
        "SELECT details FROM checklist.backup_generations WHERE id = $1",
    )
    .bind(generation.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    details.get("staged_proof_order").and_then(Value::as_i64)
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
