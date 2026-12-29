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
    let (sysid, timeline, current_lsn, lsn_bytes): (String, i32, String, i64) = sqlx::query_as(
        "SELECT (pg_control_system()).system_identifier::text,
                (pg_control_checkpoint()).timeline_id::int,
                lsn::text,
                (lsn - '0/0'::pg_lsn)::bigint
         FROM (SELECT pg_current_wal_insert_lsn() AS lsn) s",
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
    let seg_bytes: u64 = 16 * 1024 * 1024;
    let first_seg = u64::try_from(lsn_bytes).unwrap() / seg_bytes;
    let base_start = first_seg * seg_bytes;
    let base_line = json!({"kind": "base", "base_type": "full", "name": "base-fixture-1",
        "key": "system/base/base-fixture-1/base.tar.gz.seal", "timeline": timeline,
        "start_lsn": format!("{:X}/{:X}", base_start >> 32, base_start & 0xFFFF_FFFF),
        "stop_lsn": current_lsn, "system_identifier": sysid});
    let chain = "a".repeat(64);
    let wal_lines: String = (first_seg..first_seg + 16)
        .map(|seg| {
            let start = seg * seg_bytes;
            let name = format!(
                "{timeline:08X}{:08X}{:08X}",
                start >> 32,
                (start >> 24) & 0xFF
            );
            let start_lsn = format!("{:X}/{:X}", start >> 32, start & 0xFFFF_FFFF);
            let line = json!({"kind": "wal", "name": name, "timeline": timeline,
                "start_lsn": start_lsn, "system_identifier": sysid, "chain": &chain});
            format!("{line}\n")
        })
        .collect();
    tokio::fs::write(dir.join("base-ledger.jsonl"), format!("{base_line}\n"))
        .await
        .unwrap();
    tokio::fs::write(dir.join("wal-ledger.jsonl"), wal_lines)
        .await
        .unwrap();
    dir
}
