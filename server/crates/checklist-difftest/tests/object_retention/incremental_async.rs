//! CL-704 integration proof: incremental sealing, WAL snapshots, narrowed barrier,
//! resumable crash-safe retirement, and telemetry.
#[path = "incremental_legacy.rs"]
mod incremental_legacy;
#[path = "incremental_wal.rs"]
mod incremental_wal;

use super::*;
use checklist_object_delta::incremental::WalSnapshotConfig;
use incremental_legacy::seed_legacy_full_v1;
use incremental_wal::{assert_wal_snapshot_row, run_wal_snapshot_generation};
use serde_json::Value;
use std::os::unix::fs::MetadataExt;

const CL704_TICKET: &str = "cl704-async";

pub(crate) async fn incremental_zero_delta_and_reflink_from_v1() {
    let g = Gear::new().await;
    ticket(&g.f.pool, CL704_TICKET, 300).await;
    let objects = seed_three_objects(&g).await;
    let v1_gen = seed_legacy_full_v1(&g, &objects).await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let g2 = assert_v1_migration(&g, &service, v1_gen).await;
    let g3 = assert_zero_delta(&g, &service, g2).await;
    let g4 = assert_delta_generation(&g, &service, g3, objects[0].0).await;
    assert_diagnostics_backup_telemetry(&g, g4).await;
}

pub(crate) async fn wal_snapshot_and_continuous_preseal() {
    let g = Gear::new().await;
    ticket(&g.f.pool, CL704_TICKET, 300).await;
    g.object(CL704_TICKET, b"cl704-presealed-alpha").await;
    g.object(CL704_TICKET, b"cl704-presealed-beta").await;
    let presealed = g.capture.preseal_batch(64).await.unwrap();
    assert_eq!((presealed.garage_reads, presealed.encrypted), (2, 2));
    assert_eq!(g.capture.preseal_batch(64).await.unwrap().garage_reads, 0);
    let op = run_wal_snapshot_generation(&g).await;
    assert_wal_snapshot_row(&g.f.pool, op).await;
}

pub(crate) async fn narrowed_barrier_and_resumable_retirement() {
    let g = Gear::new().await;
    ticket(&g.f.pool, CL704_TICKET, 300).await;
    let (obj_a, _) = g.object(CL704_TICKET, b"cl704-obj-a").await;
    let (obj_b, _) = g.object(CL704_TICKET, b"cl704-obj-b").await;
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (g1, _) = run_generation(&g, &service, 2).await;
    let (obj_c, _) = g.object(CL704_TICKET, b"cl704-obj-c-unsealed").await;
    let g2 = verify_narrowed_barrier(&g, &service, g1, obj_a, obj_c).await;
    verify_refcount_safe_retirement(&g, &service, g1, g2, obj_a, obj_b).await;
}

async fn seed_three_objects(g: &Gear) -> [(Uuid, &'static [u8]); 3] {
    [
        (
            g.object(CL704_TICKET, b"cl704-object-one").await.0,
            b"cl704-object-one",
        ),
        (
            g.object(CL704_TICKET, b"cl704-object-two").await.0,
            b"cl704-object-two",
        ),
        (
            g.object(CL704_TICKET, b"cl704-object-three").await.0,
            b"cl704-object-three",
        ),
    ]
}

async fn assert_v1_migration(g: &Gear, service: &BackupRecords, v1_gen: Uuid) -> Uuid {
    let (g2, details) = run_generation(g, service, 3).await;
    let t = &details["telemetry"];
    let cloned = t["reflinked_objects"].as_u64().unwrap() + t["copied_objects"].as_u64().unwrap();
    assert_eq!(
        (
            cloned,
            t["garage_reads"].as_u64(),
            t["encrypted_objects"].as_u64()
        ),
        (3, Some(0), Some(0))
    );
    assert_eq!(t["bookkeeping_rows_written"], 3);
    assert!(
        t["parent_backup_id"].is_null(),
        "migrated from full_v1 {v1_gen}"
    );
    assert_sealed_files_nlink_one(g, 3).await;
    g2
}

async fn assert_zero_delta(g: &Gear, service: &BackupRecords, g2: Uuid) -> Uuid {
    let (g3, details) = run_generation(g, service, 3).await;
    let t = &details["telemetry"];
    assert_eq!(t["parent_backup_id"], g2.to_string());
    assert_eq!(
        (t["garage_reads"].as_u64(), t["encrypted_objects"].as_u64()),
        (Some(0), Some(0))
    );
    assert_eq!(
        (
            t["reused_objects"].as_u64(),
            t["bookkeeping_rows_written"].as_u64()
        ),
        (Some(3), Some(0))
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.backup_generation_deltas WHERE backup_id=$1",
    )
    .bind(g3.to_string())
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    assert_eq!(rows, 0);
    g3
}

async fn assert_delta_generation(
    g: &Gear,
    service: &BackupRecords,
    g3: Uuid,
    expired_id: Uuid,
) -> Uuid {
    g.object(CL704_TICKET, b"cl704-delta-added-1").await;
    g.object(CL704_TICKET, b"cl704-delta-added-2").await;
    expire_object(&g.f.pool, expired_id).await;
    let (g4, details) = run_generation(g, service, 4).await;
    let t = &details["telemetry"];
    assert_eq!(t["parent_backup_id"], g3.to_string());
    assert_eq!(
        (t["garage_reads"].as_u64(), t["encrypted_objects"].as_u64()),
        (Some(2), Some(2))
    );
    assert_eq!(
        (t["reused_objects"].as_u64(), t["delta_removed"].as_u64()),
        (Some(2), Some(1))
    );
    assert_eq!(t["bookkeeping_rows_written"], 3);
    let bo_rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.backup_objects WHERE backup_id=$1")
            .bind(g4.to_string())
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    assert_eq!(bo_rows, 2);
    g4
}

async fn verify_narrowed_barrier(
    g: &Gear,
    service: &BackupRecords,
    g1: Uuid,
    obj_a: Uuid,
    obj_c: Uuid,
) -> Uuid {
    let (g2, lease2, run2) = backup_start(g, service).await;
    g.capture.begin(g2).await.unwrap();
    let mut tx = g.f.pool.begin().await.unwrap();
    let frozen = checklist_object_delta::incremental::freeze_incremental(
        &mut tx,
        &g2.to_string(),
        g.managed.bucket(),
        10_000,
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        (frozen.pinned_unsealed, frozen.parent_backup_id.as_deref()),
        (1, Some(g1.to_string().as_str()))
    );
    assert_barrier_pins(&g.f.pool, g2, obj_a, obj_c).await;
    backup_finish(g, g2, &lease2, &run2, 3).await;
    let unreleased: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.backup_capture_locators WHERE backup_id=$1 AND released_at IS NULL",
    ).bind(g2.to_string()).fetch_one(&g.f.pool).await.unwrap();
    assert_eq!(unreleased, 0);
    g2
}

async fn assert_barrier_pins(pool: &PgPool, g2: Uuid, obj_a: Uuid, obj_c: Uuid) {
    let reason_a: Option<String> = sqlx::query_scalar(
        "SELECT checklist.clear_object_reason_v2(o, clock_timestamp()) FROM checklist.objects o WHERE o.id=$1",
    ).bind(obj_a).fetch_one(pool).await.unwrap();
    assert_eq!(reason_a, None);
    let (pinned_a, pinned_c): (bool, bool) = sqlx::query_as(
        "SELECT EXISTS(SELECT 1 FROM checklist.backup_capture_locators
                       WHERE backup_id=$1 AND object_id=$2 AND released_at IS NULL),
                EXISTS(SELECT 1 FROM checklist.backup_capture_locators
                       WHERE backup_id=$1 AND object_id=$3 AND released_at IS NULL)",
    )
    .bind(g2.to_string())
    .bind(obj_a)
    .bind(obj_c)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!((pinned_a, pinned_c), (false, true));
}

async fn verify_refcount_safe_retirement(
    g: &Gear,
    service: &BackupRecords,
    g1: Uuid,
    g2: Uuid,
    obj_a: Uuid,
    obj_b: Uuid,
) {
    expire_object(&g.f.pool, obj_a).await;
    let (g3, _) = run_generation(g, service, 2).await;
    let loc_a = sealed_locator(&g.f.pool, obj_a).await;
    let loc_b = sealed_locator(&g.f.pool, obj_b).await;
    retire_one_generation(g, g1).await;
    assert!(g.backup_root.join(&loc_a).is_file());
    set_keep_count(g, service, 1).await;
    retire_one_generation(g, g2).await;
    assert!(!g.backup_root.join(&loc_a).exists());
    assert!(g.backup_root.join(&loc_b).is_file());
    assert_restore_preview_works(g, service, g3).await;
}

async fn expire_object(pool: &PgPool, id: Uuid) {
    sqlx::query("UPDATE checklist.objects SET state='expired' WHERE id=$1")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
}

async fn run_generation(g: &Gear, service: &BackupRecords, expected: u64) -> (Uuid, Value) {
    let (op, lease, run) = backup_start(g, service).await;
    g.capture.begin(op).await.unwrap();
    backup_finish(g, op, &lease, &run, expected).await;
    let details: Value =
        sqlx::query_scalar("SELECT details FROM checklist.backup_generations WHERE id=$1")
            .bind(op.to_string())
            .fetch_one(&g.f.pool)
            .await
            .unwrap();
    (op, details)
}

async fn assert_sealed_files_nlink_one(g: &Gear, expected: usize) {
    let mut count = 0usize;
    let mut dirs = tokio::fs::read_dir(g.backup_root.join("system/objects"))
        .await
        .unwrap();
    while let Some(d) = dirs.next_entry().await.unwrap() {
        count += count_nlink_one(&d.path()).await;
    }
    assert_eq!(count, expected);
}

async fn count_nlink_one(dir: &std::path::Path) -> usize {
    let mut count = 0usize;
    let mut files = tokio::fs::read_dir(dir).await.unwrap();
    while let Some(f) = files.next_entry().await.unwrap() {
        assert_eq!(
            tokio::fs::symlink_metadata(f.path()).await.unwrap().nlink(),
            1
        );
        count += 1;
    }
    count
}

async fn assert_diagnostics_backup_telemetry(g: &Gear, latest: Uuid) {
    let diag =
        g.f.service
            .compatibility_read(
                &g.f.owner.access_token,
                None,
                "diagnostics_summary",
                &json!({}),
            )
            .await
            .unwrap();
    let lg = &diag["backup"]["latest_generation"];
    assert_eq!(
        (lg["backup_id"].as_str(), lg["storage_format"].as_str()),
        (Some(latest.to_string().as_str()), Some("incremental_v2"))
    );
    assert_eq!(lg["telemetry"]["garage_reads"], 2);
    assert!(lg["telemetry"]["phase_ms"]["total_ms"].is_number());
}

async fn sealed_locator(pool: &PgPool, object_id: Uuid) -> String {
    sqlx::query_scalar("SELECT locator FROM checklist.backup_sealed_objects WHERE object_id=$1")
        .bind(object_id)
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn retire_one_generation(g: &Gear, generation: Uuid) {
    let mut tx = g.f.pool.begin().await.unwrap();
    let preview = backup_records::prune_preview(&mut tx, backup_records::Selection::Complete)
        .await
        .unwrap();
    let digest = serde_json::from_value(preview["preview_sha256"].clone()).unwrap();
    let admitted =
        backup_records::admit_prune(&mut tx, backup_records::Selection::Complete, digest)
            .await
            .unwrap();
    tx.commit().await.unwrap();
    let item = admitted
        .into_iter()
        .find(|e| e.backup_id == generation.to_string())
        .unwrap();
    let proof = g.capture.retire(generation, &item.intent).await.unwrap();
    let mut finish = g.f.pool.begin().await.unwrap();
    checklist_api_backup::finish_prune(&mut finish, proof).await.unwrap();
    finish.commit().await.unwrap();
}

async fn set_keep_count(g: &Gear, service: &BackupRecords, count: u32) {
    let args = json!({"backup_keep_count": count});
    let proof = sign_command(&g.f, Method::RetentionSet.name(), None, &args).await;
    let res = backup_api::submit(
        service,
        &g.f.owner.access_token,
        None,
        Method::RetentionSet,
        &args,
        proof.mutation(),
    )
    .await
    .unwrap();
    assert!(matches!(
        res.outcome,
        ReceiptOutcome::Terminal(Terminal::Success(_))
    ));
}

async fn assert_restore_preview_works(g: &Gear, service: &BackupRecords, generation: Uuid) {
    let args = json!({"backup_id": generation.to_string()});
    let proof = sign_command(&g.f, Method::RestorePreview.name(), None, &args).await;
    let res = backup_api::submit(
        service,
        &g.f.owner.access_token,
        None,
        Method::RestorePreview,
        &args,
        proof.mutation(),
    )
    .await
    .unwrap();
    assert!(matches!(res.outcome, ReceiptOutcome::Operation(_)));
}
