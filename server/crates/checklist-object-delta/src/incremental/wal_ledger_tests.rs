use super::*;
use checklist_object_operations::{
    backend::Locator,
    backups::{FileProof, StoredObject},
};
use serde_json::json;
use std::path::PathBuf;
use tokio::io::AsyncWriteExt;
use uuid::Uuid;

const SYSID: &str = "7420000000000000001";
const TIMELINE: i64 = 1;
const SEG1: &str = "000000010000000000000001";
const SEG2: &str = "000000010000000000000002";
const SEG3: &str = "000000010000000000000003";
const SEG4: &str = "000000010000000000000004";

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cl996-wal-{label}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    async fn write(&self, name: &str, body: &str) {
        tokio::fs::write(self.0.join(name), body).await.unwrap();
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn wal_line(name: &str, start_lsn: &str) -> String {
    let obj = json!({
        "kind": "wal", "name": name, "timeline": TIMELINE,
        "start_lsn": start_lsn, "system_identifier": SYSID, "sealed_at": "2026-12-28T00:00:00Z",
    });
    format!("{obj}\n")
}

fn retired_line(name: &str) -> String {
    format!("{}\n", json!({"kind": "retired", "name": name}))
}

fn base_line(name: &str, start_lsn: &str, stop_lsn: &str, parent: Option<&str>) -> String {
    let mut obj = json!({
        "kind": "base", "name": name, "timeline": TIMELINE,
        "start_lsn": start_lsn, "stop_lsn": stop_lsn, "system_identifier": SYSID,
    });
    if let Some(parent) = parent {
        obj["parent"] = json!(parent);
    }
    format!("{obj}\n")
}

async fn verify_checkpoint(dir: &Path, base_backup: &str, end_lsn: &str) -> Res<WalCheckpoint> {
    let (generation, incarnation) = (Uuid::new_v4(), Uuid::new_v4());
    let cp = WalCheckpoint {
        format: WAL_CHECKPOINT_FORMAT.into(),
        generation,
        incarnation,
        system_identifier: SYSID.into(),
        timeline: TIMELINE,
        base_backup: base_backup.into(),
        end_lsn: end_lsn.into(),
        restore_point: Some("gen-test".into()),
        event_head: 42,
        authority_epoch: Some(1),
        ledger_sha256: "a".repeat(64),
        object_manifest_digest: None,
        wal_segment: SEG3.into(),
        wal_sealed_at: Some("2026-12-28T00:00:00Z".into()),
    };
    let database = StoredObject {
        locator: Locator::new(
            "checklist-recovery",
            &format!("system/backups/{generation}/database/{}", Uuid::new_v4()),
        )
        .unwrap(),
        proof: FileProof {
            bytes: 16,
            sha256: [1; 32],
        },
    };
    let header: SnapshotManifestHeader = serde_json::from_value(json!({
        "format": "checklist-store-snapshot", "version": 2, "generation": generation,
        "incarnation": incarnation, "event_head": 42, "objects": 0, "logical_bytes": 0,
        "database": database, "database_kind": "wal_lsn",
        "base_backup": base_backup, "end_lsn": end_lsn,
    }))
    .unwrap();
    let bytes = serde_json::to_vec(&cp).unwrap();
    parse_and_verify_wal_checkpoint(&bytes, &header, Some(dir)).await
}

async fn assert_tailer_state(
    tailer: &mut WalLedgerTailer,
    expected_offset: usize,
    bounds: BaseBounds,
    target: u64,
    expected_seg: Option<&str>,
) {
    tailer.refresh().await.unwrap();
    assert_eq!(tailer.offset, expected_offset as u64);
    let actual = tailer.covers(bounds, target, TIMELINE, SYSID).map(|r| r.0);
    assert_eq!(actual.as_deref(), expected_seg);
}

#[test]
fn parse_lsn_enforces_strict_u32_halves() {
    assert_eq!(parse_lsn("0/0"), Some(0));
    assert_eq!(parse_lsn("0/1000000"), Some(0x0100_0000));
    assert_eq!(parse_lsn("1/FFFFFFFF"), Some(0x0000_0001_FFFF_FFFF));
    assert_eq!(parse_lsn("FFFFFFFF/FFFFFFFF"), Some(u64::MAX));
    for invalid in [
        "0/100000000",
        "0/FFFFFFFFF",
        "100000000/0",
        "+1/0",
        "0/+1",
        "-1/0",
        "0/",
        "/0",
        "0/1/2",
    ] {
        assert_eq!(parse_lsn(invalid), None, "expected None for {invalid}");
    }
}

#[tokio::test]
async fn contiguous_pitr_passes_and_enforces_half_open_lsn_bounds() {
    let tmp = TempDir::new("contiguous");
    tmp.write(
        "base-ledger.jsonl",
        &base_line("base-1", "0/1000028", "0/1800000", None),
    )
    .await;
    let wal = [
        wal_line(SEG3, "0/3000000"),
        wal_line(SEG1, "0/1000000"),
        wal_line(SEG2, "0/2000000"),
    ]
    .concat();
    tmp.write("wal-ledger.jsonl", &wal).await;

    assert!(
        verify_checkpoint(&tmp.0, "base-1", "0/3500000")
            .await
            .is_ok()
    );
    assert!(
        verify_checkpoint(&tmp.0, "base-1", "0/3000000")
            .await
            .is_ok()
    );
    assert!(matches!(
        verify_checkpoint(&tmp.0, "base-1", "0/4000000").await,
        Err(Error::Unproved)
    ));
    assert!(matches!(
        verify_checkpoint(&tmp.0, "base-1", "0/1500000").await,
        Err(Error::Unproved)
    ));
}

#[tokio::test]
async fn gapped_or_retired_wal_segments_fail_closed_even_with_higher_segment() {
    let tmp = TempDir::new("gapped");
    tmp.write(
        "base-ledger.jsonl",
        &base_line("base-1", "0/1000000", "0/1500000", None),
    )
    .await;
    let four = [
        wal_line(SEG1, "0/1000000"),
        wal_line(SEG2, "0/2000000"),
        wal_line(SEG3, "0/3000000"),
        wal_line(SEG4, "0/4000000"),
    ]
    .concat();
    tmp.write("wal-ledger.jsonl", &format!("{four}{}", retired_line(SEG2)))
        .await;
    assert!(matches!(
        verify_checkpoint(&tmp.0, "base-1", "0/3500000").await,
        Err(Error::Unproved)
    ));

    tmp.write("wal-ledger.jsonl", &format!("{four}{}", retired_line(SEG3)))
        .await;
    assert!(matches!(
        verify_checkpoint(&tmp.0, "base-1", "0/3500000").await,
        Err(Error::Unproved)
    ));
}

#[tokio::test]
async fn retired_parent_base_fails_closed() {
    let tmp = TempDir::new("retired-parent");
    let bases = [
        base_line("base-root", "0/1000000", "0/1100000", None),
        base_line("base-inc", "0/1000000", "0/1500000", Some("base-root")),
        retired_line("base-root"),
    ]
    .concat();
    let wal = [
        wal_line(SEG1, "0/1000000"),
        wal_line(SEG2, "0/2000000"),
        wal_line(SEG3, "0/3000000"),
    ]
    .concat();
    tmp.write("base-ledger.jsonl", &bases).await;
    tmp.write("wal-ledger.jsonl", &wal).await;
    assert!(matches!(
        verify_checkpoint(&tmp.0, "base-inc", "0/3500000").await,
        Err(Error::Unproved)
    ));
}

#[tokio::test]
async fn tailer_handles_incremental_append_partial_lines_truncation_and_rename() {
    let tmp = TempDir::new("tailer");
    let wal_path = tmp.0.join("wal-ledger.jsonl");
    let bounds = BaseBounds {
        start_lsn: 0x0100_0000,
        stop_lsn: Some(0x0150_0000),
    };
    let mut tailer = WalLedgerTailer::new(&tmp.0);
    assert_tailer_state(&mut tailer, 0, bounds, 0x0250_0000, None).await;

    let (line1, line2) = (wal_line(SEG1, "0/1000000"), wal_line(SEG2, "0/2000000"));
    let split = line2.len() / 2;
    tmp.write("wal-ledger.jsonl", &format!("{line1}{}", &line2[..split]))
        .await;
    assert_tailer_state(&mut tailer, line1.len(), bounds, 0x0250_0000, None).await;

    let mut file = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&wal_path)
        .await
        .unwrap();
    file.write_all(&line2.as_bytes()[split..]).await.unwrap();
    file.flush().await.unwrap();
    drop(file);
    assert_tailer_state(
        &mut tailer,
        line1.len() + line2.len(),
        bounds,
        0x0250_0000,
        Some(SEG2),
    )
    .await;

    // Truncation resets offset and drops removed segments.
    tmp.write("wal-ledger.jsonl", &line1).await;
    assert_tailer_state(&mut tailer, line1.len(), bounds, 0x0250_0000, None).await;

    // Atomic rename (new inode, larger content) resets and loads replacement ledger.
    let replaced = format!("{line1}{line2}{}", wal_line(SEG3, "0/3000000"));
    tmp.write("wal-ledger.jsonl.tmp", &replaced).await;
    tokio::fs::rename(tmp.0.join("wal-ledger.jsonl.tmp"), &wal_path)
        .await
        .unwrap();
    assert_tailer_state(&mut tailer, replaced.len(), bounds, 0x0350_0000, Some(SEG3)).await;
}

#[tokio::test]
async fn wait_for_wal_seal_waits_for_contiguous_append() {
    let tmp = TempDir::new("wait");
    let wal_path = tmp.0.join("wal-ledger.jsonl");
    tmp.write("wal-ledger.jsonl", &wal_line(SEG1, "0/1000000"))
        .await;
    let line2 = wal_line(SEG2, "0/2000000");
    let appender = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&wal_path)
            .await
            .unwrap();
        file.write_all(line2.as_bytes()).await.unwrap();
        file.flush().await.unwrap();
    });
    let cfg = WalSnapshotConfig {
        state_dir: tmp.0.clone(),
        max_wait: Duration::from_secs(3),
    };
    let bounds = BaseBounds {
        start_lsn: 0x0100_0000,
        stop_lsn: Some(0x0120_0000),
    };
    let (seg, sealed_at, _) = wait_for_wal_seal(&cfg, bounds, "0/2200000", TIMELINE, SYSID)
        .await
        .unwrap();
    appender.await.unwrap();
    assert_eq!(seg, SEG2);
    assert_eq!(sealed_at.as_deref(), Some("2026-12-28T00:00:00Z"));
}
