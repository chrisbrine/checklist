//! CL-704 WAL snapshot generations and their WAL ledger seed.
use super::*;

pub(super) async fn run_wal_snapshot_generation(g: &Gear) -> Uuid {
    let wal_state = seed_wal_ledger_covering_current_lsn(g).await;
    let capture = Captures::new(
        g.f.pool.clone(),
        g.f.store.identity().incarnation,
        g.managed.clone(),
        g.recovery.clone(),
    )
    .unwrap()
    .with_wal_config(WalSnapshotConfig {
        state_dir: wal_state,
        max_wait: Duration::from_secs(5),
    });
    let service = BackupRecords::new(g.f.store.clone(), g.f.service.clone());
    let (op, lease, run) = backup_start(g, &service).await;
    capture.begin(op).await.unwrap();
    let db = g.scratch.join(format!("wal-db-{op}"));
    let manifest = g.scratch.join(format!("wal-mf-{op}"));
    let files = CaptureFiles {
        database: &db,
        manifest: &manifest,
    };
    let verified = capture
        .materialize(op, files, &InterruptedDump)
        .await
        .unwrap();
    CaptureFiles {
        database: &db,
        manifest: &manifest,
    }
    .retire()
    .await
    .unwrap();
    publish_finished_backup(g, op, &lease, &run, verified).await;
    op
}

pub(super) async fn assert_wal_snapshot_row(pool: &PgPool, op: Uuid) {
    let (end_lsn, base_name, mf_digest, details): (
        Option<String>,
        Option<String>,
        Option<Vec<u8>>,
        Value,
    ) = sqlx::query_as(
        "SELECT end_lsn, base_backup_name, object_manifest_digest, details
             FROM checklist.backup_generations WHERE id=$1",
    )
    .bind(op.to_string())
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(end_lsn.is_some());
    assert_eq!(base_name.as_deref(), Some("base-fixture-1"));
    assert_eq!(mf_digest.as_ref().map(Vec::len), Some(32));
    assert_eq!(
        (
            details["telemetry"]["garage_reads"].as_u64(),
            details["telemetry"]["delta_added"].as_u64()
        ),
        (Some(0), Some(2))
    );
}

pub(super) async fn seed_wal_ledger_covering_current_lsn(g: &Gear) -> PathBuf {
    let (sysid, timeline, current_lsn): (String, i32, String) = sqlx::query_as(
        "SELECT (pg_control_system()).system_identifier::text,
                (pg_control_checkpoint()).timeline_id::int,
                pg_current_wal_insert_lsn()::text",
    )
    .fetch_one(&g.f.pool)
    .await
    .unwrap();
    let dir = g.scratch.join(format!("wal-state-{}", Uuid::new_v4()));
    tokio::fs::create_dir_all(&dir).await.unwrap();
    tokio::fs::write(
        dir.join("config.json"),
        serde_json::to_vec(&json!({"system_identifier": sysid})).unwrap(),
    )
    .await
    .unwrap();
    let base_line = json!({"kind": "base", "base_type": "full", "name": "base-fixture-1",
        "key": "system/base/base-fixture-1/base.tar.gz.seal", "timeline": timeline,
        "start_lsn": "0/1000000", "stop_lsn": current_lsn, "system_identifier": sysid});
    let wal_line = json!({"kind": "wal", "name": format!("{timeline:08X}000000FF00000000"),
        "timeline": timeline, "start_lsn": "FF/00000000", "system_identifier": sysid, "chain": "a".repeat(64)});
    tokio::fs::write(dir.join("base-ledger.jsonl"), format!("{base_line}\n"))
        .await
        .unwrap();
    tokio::fs::write(dir.join("wal-ledger.jsonl"), format!("{wal_line}\n"))
        .await
        .unwrap();
    dir
}
