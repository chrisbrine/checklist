#[path = "wal_tailer.rs"]
mod wal_tailer;

use super::{
    manifest_v2::SnapshotManifestHeader,
    types::{WAL_CHECKPOINT_FORMAT, WalCheckpoint, WalSnapshotConfig},
};
use crate::{Res, unproved};
use checklist_object_operations::StorageError as Error;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    time::{Duration, Instant},
};

pub(super) use wal_tailer::BaseBounds;
use wal_tailer::WalLedgerTailer;

const WAL_POLL_INTERVAL: Duration = Duration::from_millis(100);
const MAX_CHECKPOINT_BYTES: usize = 64 * 1024;

#[derive(Deserialize)]
struct BaseLedgerEntry {
    kind: String,
    name: String,
    #[serde(default)]
    parent: Option<String>,
    #[serde(default)]
    timeline: Option<i64>,
    #[serde(default)]
    start_lsn: Option<String>,
    #[serde(default)]
    stop_lsn: Option<String>,
    #[serde(default)]
    system_identifier: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LiveBase {
    pub(super) name: String,
    pub(super) bounds: BaseBounds,
}

/// Authenticate a decrypted `WalCheckpoint` against its manifest header and,
/// when configured, confirm its base and contiguous WAL range remain live.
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
    let valid_ledger =
        cp.ledger_sha256.len() == 64 && cp.ledger_sha256.bytes().all(|b| b.is_ascii_hexdigit());
    cp.format == WAL_CHECKPOINT_FORMAT
        && cp.generation == header.generation
        && cp.incarnation == header.incarnation
        && cp.event_head == header.event_head
        && header.base_backup.as_deref() == Some(cp.base_backup.as_str())
        && header.end_lsn.as_deref() == Some(cp.end_lsn.as_str())
        && valid_ledger
}

async fn verify_checkpoint_ledger(dir: &Path, cp: &WalCheckpoint, target: u64) -> Res<()> {
    let bases = live_bases(dir, &cp.system_identifier, cp.timeline).await?;
    let base = bases
        .into_iter()
        .find(|base| base.name == cp.base_backup)
        .ok_or(Error::Unproved)?;
    let mut tailer = WalLedgerTailer::new(dir);
    tailer.refresh().await?;
    tailer
        .covers(base.bounds, target, cp.timeline, &cp.system_identifier)
        .ok_or(Error::Unproved)?;
    Ok(())
}

pub(crate) fn parse_lsn(text: &str) -> Option<u64> {
    let (hi, lo) = text.split_once('/')?;
    if !is_hex_half(hi) || !is_hex_half(lo) {
        return None;
    }
    let hi = u32::from_str_radix(hi, 16).ok()?;
    let lo = u32::from_str_radix(lo, 16).ok()?;
    Some((u64::from(hi) << 32) | u64::from(lo))
}

fn is_hex_half(part: &str) -> bool {
    !part.is_empty() && part.bytes().all(|b| b.is_ascii_hexdigit())
}

fn complete_lines(raw: &str) -> impl Iterator<Item = &str> {
    let slice = match raw.rfind('\n') {
        Some(pos) => &raw[..pos],
        None => "",
    };
    slice.lines().filter(|line| !line.trim().is_empty())
}

async fn live_bases(state_dir: &Path, sysid: &str, timeline: i64) -> Res<Vec<LiveBase>> {
    let raw = tokio::fs::read_to_string(state_dir.join("base-ledger.jsonl"))
        .await
        .map_err(unproved)?;
    let mut latest: BTreeMap<String, (usize, BaseLedgerEntry)> = BTreeMap::new();
    for (seq, line) in complete_lines(&raw).enumerate() {
        if let Ok(entry) = serde_json::from_str::<BaseLedgerEntry>(line) {
            latest.insert(entry.name.clone(), (seq, entry));
        }
    }
    let mut ordered: Vec<(usize, LiveBase)> = latest
        .values()
        .filter_map(|(seq, entry)| {
            let base = parse_live_base(entry, &latest, sysid, timeline)?;
            Some((*seq, base))
        })
        .collect();
    ordered.sort_unstable_by_key(|(seq, _)| *seq);
    Ok(ordered.into_iter().map(|(_, base)| base).collect())
}

fn parse_live_base(
    entry: &BaseLedgerEntry,
    latest: &BTreeMap<String, (usize, BaseLedgerEntry)>,
    sysid: &str,
    timeline: i64,
) -> Option<LiveBase> {
    if entry.kind != "base"
        || entry.system_identifier.as_deref() != Some(sysid)
        || entry.timeline != Some(timeline)
    {
        return None;
    }
    let start_lsn = entry.start_lsn.as_deref().and_then(parse_lsn)?;
    let stop_lsn = match entry.stop_lsn.as_deref() {
        Some(raw) => Some(parse_lsn(raw).filter(|&stop| stop >= start_lsn)?),
        None => None,
    };
    if !parent_chain_live(entry.parent.as_deref(), latest, sysid) {
        return None;
    }
    Some(LiveBase {
        name: entry.name.clone(),
        bounds: BaseBounds {
            start_lsn,
            stop_lsn,
        },
    })
}

fn parent_chain_live<'a>(
    mut current: Option<&'a str>,
    latest: &'a BTreeMap<String, (usize, BaseLedgerEntry)>,
    sysid: &str,
) -> bool {
    let mut seen = BTreeSet::new();
    while let Some(name) = current {
        if !seen.insert(name) {
            return false;
        }
        let Some((_, entry)) = latest.get(name) else {
            return false;
        };
        if entry.kind != "base" || entry.system_identifier.as_deref() != Some(sysid) {
            return false;
        }
        current = entry.parent.as_deref();
    }
    true
}

pub(super) async fn latest_base(state_dir: &Path, sysid: &str, timeline: i64) -> Res<LiveBase> {
    live_bases(state_dir, sysid, timeline)
        .await?
        .pop()
        .ok_or(Error::Unproved)
}

pub(super) async fn wait_for_wal_seal(
    cfg: &WalSnapshotConfig,
    bounds: BaseBounds,
    target_lsn: &str,
    timeline: i64,
    sysid: &str,
) -> Res<(String, Option<String>, u64)> {
    let target = parse_lsn(target_lsn).ok_or(Error::Unproved)?;
    if !bounds.allows_target(target) {
        return Err(Error::Unproved);
    }
    let started = Instant::now();
    let mut tailer = WalLedgerTailer::new(&cfg.state_dir);
    loop {
        tailer.refresh().await?;
        if let Some((seg, sealed_at)) = tailer.covers(bounds, target, timeline, sysid) {
            return Ok((seg, sealed_at, started.elapsed().as_millis() as u64));
        }
        if started.elapsed() >= cfg.max_wait {
            return Err(Error::CaptureDeadline);
        }
        tokio::time::sleep(WAL_POLL_INTERVAL).await;
    }
}

#[cfg(test)]
#[path = "wal_ledger_tests.rs"]
mod tests;
