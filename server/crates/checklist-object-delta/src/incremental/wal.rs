use super::types::{WAL_CHECKPOINT_FORMAT, WalCheckpoint, WalSnapshotConfig};
use crate::{Res, unproved};
use checklist_object_operations::StorageError as Error;
use serde::Deserialize;
use sqlx::PgConnection;
use std::{
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

const WAL_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;
const WAL_POLL_INTERVAL: Duration = Duration::from_millis(100);

pub struct WalPin {
    system_identifier: String,
    timeline: i64,
    event_head: i64,
    ledger_sha256: String,
    base_backup: String,
    end_lsn: String,
    restore_point: Option<String>,
    can_switch_wal: bool,
}

pub struct WalPoint {
    pub checkpoint: WalCheckpoint,
    pub wal_seal_ms: u64,
}

#[derive(Deserialize)]
struct BaseLedgerEntry {
    kind: String,
    name: String,
    system_identifier: String,
}

#[derive(Deserialize)]
struct WalLedgerEntry {
    kind: String,
    name: String,
    #[serde(default)]
    timeline: Option<i64>,
    #[serde(default)]
    start_lsn: Option<String>,
    #[serde(default)]
    end_lsn: Option<String>,
    #[serde(default)]
    system_identifier: Option<String>,
    #[serde(default)]
    sealed_at: Option<String>,
}

#[derive(sqlx::FromRow)]
struct DbWalState {
    system_identifier: String,
    timeline: i64,
    event_head: i64,
    ledger_sha256: String,
    can_restore_point: bool,
    can_switch_wal: bool,
}

/// Pin the WAL LSN and database identity inside a short transaction.
pub async fn pin_wal_lsn(
    db: &mut PgConnection,
    operation: Uuid,
    cfg: &WalSnapshotConfig,
) -> Res<WalPin> {
    let state: DbWalState = sqlx::query_as(include_str!("wal_state.sql"))
        .fetch_one(&mut *db)
        .await?;
    let base_backup = latest_base_name(&cfg.state_dir, &state.system_identifier)?;
    let restore_name = format!("gen-{operation}");
    let (end_lsn, restore_point) = if state.can_restore_point {
        let lsn: String = sqlx::query_scalar("SELECT pg_create_restore_point($1)::text")
            .bind(&restore_name)
            .fetch_one(&mut *db)
            .await?;
        (lsn, Some(restore_name))
    } else {
        let lsn: String = sqlx::query_scalar("SELECT pg_current_wal_insert_lsn()::text")
            .fetch_one(&mut *db)
            .await?;
        (lsn, None)
    };
    Ok(WalPin {
        system_identifier: state.system_identifier,
        timeline: state.timeline,
        event_head: state.event_head,
        ledger_sha256: state.ledger_sha256,
        base_backup,
        end_lsn,
        restore_point,
        can_switch_wal: state.can_switch_wal,
    })
}

/// Outside any long transaction: switch WAL if permitted and wait for the WAL
/// sealer ledger to cover `pin.end_lsn`.
pub async fn finish_wal_seal(
    db: &mut PgConnection,
    operation: Uuid,
    incarnation: Uuid,
    cfg: &WalSnapshotConfig,
    pin: WalPin,
) -> Res<WalPoint> {
    if pin.can_switch_wal {
        let _ = sqlx::query("SELECT pg_switch_wal()")
            .execute(&mut *db)
            .await;
    }
    let (wal_segment, wal_sealed_at, wal_seal_ms) =
        wait_for_wal_seal(cfg, &pin.end_lsn, pin.timeline, &pin.system_identifier).await?;
    Ok(WalPoint {
        checkpoint: WalCheckpoint {
            format: WAL_CHECKPOINT_FORMAT.into(),
            generation: operation,
            incarnation,
            system_identifier: pin.system_identifier,
            timeline: pin.timeline,
            base_backup: pin.base_backup,
            end_lsn: pin.end_lsn,
            restore_point: pin.restore_point,
            event_head: pin.event_head,
            ledger_sha256: pin.ledger_sha256,
            object_manifest_digest: None,
            wal_segment,
            wal_sealed_at,
        },
        wal_seal_ms,
    })
}

pub(crate) fn parse_lsn(text: &str) -> Option<u64> {
    let (hi, lo) = text.split_once('/')?;
    let hi = u64::from_str_radix(hi, 16).ok()?;
    let lo = u64::from_str_radix(lo, 16).ok()?;
    Some((hi << 32) | lo)
}

fn latest_base_name(state_dir: &Path, sysid: &str) -> Res<String> {
    let path = state_dir.join("base-ledger.jsonl");
    let raw = std::fs::read_to_string(&path).map_err(unproved)?;
    raw.lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .find_map(|line| {
            let entry: BaseLedgerEntry = serde_json::from_str(line).ok()?;
            (entry.kind == "base" && entry.system_identifier == sysid).then_some(entry.name)
        })
        .ok_or(Error::Unproved)
}

async fn wait_for_wal_seal(
    cfg: &WalSnapshotConfig,
    target_lsn: &str,
    timeline: i64,
    sysid: &str,
) -> Res<(String, Option<String>, u64)> {
    let target = parse_lsn(target_lsn).ok_or(Error::Unproved)?;
    let started = Instant::now();
    loop {
        if let Some((seg, sealed_at)) = sealed_wal_covers(&cfg.state_dir, target, timeline, sysid)?
        {
            return Ok((seg, sealed_at, started.elapsed().as_millis() as u64));
        }
        if started.elapsed() >= cfg.max_wait {
            return Err(Error::CaptureDeadline);
        }
        tokio::time::sleep(WAL_POLL_INTERVAL).await;
    }
}

fn sealed_wal_covers(
    state_dir: &Path,
    target: u64,
    timeline: i64,
    sysid: &str,
) -> Res<Option<(String, Option<String>)>> {
    let path = state_dir.join("wal-ledger.jsonl");
    let raw = match std::fs::read_to_string(&path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Unproved),
    };
    for line in raw.lines().rev() {
        let Ok(entry) = serde_json::from_str::<WalLedgerEntry>(line) else {
            continue;
        };
        if entry.kind != "wal"
            || entry.timeline != Some(timeline)
            || entry.system_identifier.as_deref() != Some(sysid)
        {
            continue;
        }
        let end = entry.end_lsn.as_deref().and_then(parse_lsn).or_else(|| {
            entry
                .start_lsn
                .as_deref()
                .and_then(parse_lsn)
                .map(|s| s.saturating_add(WAL_SEGMENT_BYTES))
        });
        if end.is_some_and(|e| e > target) {
            return Ok(Some((entry.name, entry.sealed_at)));
        }
    }
    Ok(None)
}
