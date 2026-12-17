use super::{
    manifest_v2::SnapshotManifestHeader,
    types::{WAL_CHECKPOINT_FORMAT, WalCheckpoint, WalSnapshotConfig},
};
use crate::{Res, unproved};
use checklist_object_operations::StorageError as Error;
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    time::{Duration, Instant},
};

const WAL_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;
const WAL_POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_CHECKPOINT_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
struct BaseLedgerEntry {
    kind: String,
    name: String,
    #[serde(default)]
    system_identifier: Option<String>,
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

/// Authenticate a decrypted `WalCheckpoint` against its manifest header and,
/// when configured, confirm its base and WAL range remain live in the ledger.
pub async fn parse_and_verify_wal_checkpoint(
    bytes: &[u8],
    header: &SnapshotManifestHeader,
    state_dir: Option<&Path>,
) -> Res<WalCheckpoint> {
    if bytes.len() > MAX_CHECKPOINT_BYTES {
        return Err(Error::Unproved);
    }
    let cp: WalCheckpoint = serde_json::from_slice(bytes).map_err(unproved)?;
    let target = parse_lsn(&cp.end_lsn).ok_or(Error::Unproved)?;
    if !checkpoint_matches_header(&cp, header) {
        return Err(Error::Unproved);
    }
    if let Some(dir) = state_dir {
        verify_checkpoint_ledger(dir, &cp, target).await?;
    }
    Ok(cp)
}

fn checkpoint_matches_header(cp: &WalCheckpoint, header: &SnapshotManifestHeader) -> bool {
    let valid_ledger = cp.ledger_sha256.len() == 64
        && cp.ledger_sha256.bytes().all(|b| b.is_ascii_hexdigit());
    cp.format == WAL_CHECKPOINT_FORMAT
        && cp.generation == header.generation
        && cp.incarnation == header.incarnation
        && cp.event_head == header.event_head
        && header.base_backup.as_deref() == Some(cp.base_backup.as_str())
        && header.end_lsn.as_deref() == Some(cp.end_lsn.as_str())
        && valid_ledger
}

async fn verify_checkpoint_ledger(dir: &Path, cp: &WalCheckpoint, target: u64) -> Res<()> {
    let bases = live_bases(dir, &cp.system_identifier).await?;
    if !bases.iter().any(|name| name == &cp.base_backup) {
        return Err(Error::Unproved);
    }
    if sealed_wal_covers(dir, target, cp.timeline, &cp.system_identifier)
        .await?
        .is_none()
    {
        return Err(Error::Unproved);
    }
    Ok(())
}

pub(crate) fn parse_lsn(text: &str) -> Option<u64> {
    let (hi, lo) = text.split_once('/')?;
    let hi = u64::from_str_radix(hi, 16).ok()?;
    let lo = u64::from_str_radix(lo, 16).ok()?;
    Some((hi << 32) | lo)
}

fn complete_lines(raw: &str) -> impl Iterator<Item = &str> {
    let slice = match raw.rfind('\n') {
        Some(pos) => &raw[..pos],
        None => "",
    };
    slice.lines().filter(|line| !line.trim().is_empty())
}

async fn live_bases(state_dir: &Path, sysid: &str) -> Res<Vec<String>> {
    let raw = tokio::fs::read_to_string(state_dir.join("base-ledger.jsonl"))
        .await
        .map_err(unproved)?;
    let (mut bases, mut retired) = (Vec::new(), HashSet::new());
    for line in complete_lines(&raw) {
        let Ok(entry) = serde_json::from_str::<BaseLedgerEntry>(line) else {
            continue;
        };
        if entry.kind == "retired" {
            retired.insert(entry.name);
        } else if entry.kind == "base" && entry.system_identifier.as_deref() == Some(sysid) {
            bases.push(entry.name);
        }
    }
    bases.retain(|name| !retired.contains(name));
    Ok(bases)
}

pub(super) async fn latest_base_name(state_dir: &Path, sysid: &str) -> Res<String> {
    live_bases(state_dir, sysid)
        .await?
        .pop()
        .ok_or(Error::Unproved)
}

pub(super) async fn wait_for_wal_seal(
    cfg: &WalSnapshotConfig,
    target_lsn: &str,
    timeline: i64,
    sysid: &str,
) -> Res<(String, Option<String>, u64)> {
    let target = parse_lsn(target_lsn).ok_or(Error::Unproved)?;
    let started = Instant::now();
    loop {
        if let Some((seg, sealed_at)) =
            sealed_wal_covers(&cfg.state_dir, target, timeline, sysid).await?
        {
            return Ok((seg, sealed_at, started.elapsed().as_millis() as u64));
        }
        if started.elapsed() >= cfg.max_wait {
            return Err(Error::CaptureDeadline);
        }
        tokio::time::sleep(WAL_POLL_INTERVAL).await;
    }
}

async fn sealed_wal_covers(
    state_dir: &Path,
    target: u64,
    timeline: i64,
    sysid: &str,
) -> Res<Option<(String, Option<String>)>> {
    let raw = match tokio::fs::read_to_string(state_dir.join("wal-ledger.jsonl")).await {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Unproved),
    };
    let mut latest: HashMap<String, WalLedgerEntry> = HashMap::new();
    for line in complete_lines(&raw) {
        if let Ok(entry) = serde_json::from_str::<WalLedgerEntry>(line) {
            latest.insert(entry.name.clone(), entry);
        }
    }
    for entry in latest.into_values() {
        if entry.kind == "wal"
            && entry.timeline == Some(timeline)
            && entry.system_identifier.as_deref() == Some(sysid)
            && wal_entry_end(&entry).is_some_and(|e| e > target)
        {
            return Ok(Some((entry.name, entry.sealed_at)));
        }
    }
    Ok(None)
}

fn wal_entry_end(entry: &WalLedgerEntry) -> Option<u64> {
    entry.end_lsn.as_deref().and_then(parse_lsn).or_else(|| {
        entry
            .start_lsn
            .as_deref()
            .and_then(parse_lsn)
            .map(|s| s.saturating_add(WAL_SEGMENT_BYTES))
    })
}
