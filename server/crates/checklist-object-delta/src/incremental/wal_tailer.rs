use super::parse_lsn;
use crate::{Res, unproved};
use checklist_object_operations::StorageError as Error;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    fs::Metadata,
    io::{ErrorKind, SeekFrom},
    path::{Path, PathBuf},
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

const WAL_SEGMENT_BYTES: u64 = 16 * 1024 * 1024;

#[cfg(unix)]
type FileIdentity = (u64, u64);
#[cfg(not(unix))]
type FileIdentity = ();

#[cfg(unix)]
fn file_identity(meta: &Metadata) -> FileIdentity {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn file_identity(_meta: &Metadata) -> FileIdentity {}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::incremental) struct BaseBounds {
    pub(in crate::incremental) start_lsn: u64,
    pub(in crate::incremental) stop_lsn: Option<u64>,
}

impl BaseBounds {
    pub(super) fn allows_target(self, target: u64) -> bool {
        target >= self.start_lsn && self.stop_lsn.is_none_or(|stop| target >= stop)
    }
}

struct WalRange<'a> {
    start: u64,
    end: u64,
    name: &'a str,
    sealed_at: Option<&'a str>,
}

pub(super) struct WalLedgerTailer {
    path: PathBuf,
    pub(super) offset: u64,
    file_id: Option<FileIdentity>,
    latest: BTreeMap<String, WalLedgerEntry>,
}

impl WalLedgerTailer {
    pub(super) fn new(state_dir: &Path) -> Self {
        Self {
            path: state_dir.join("wal-ledger.jsonl"),
            offset: 0,
            file_id: None,
            latest: BTreeMap::new(),
        }
    }

    fn reset(&mut self) {
        self.offset = 0;
        self.file_id = None;
        self.latest.clear();
    }

    pub(super) async fn refresh(&mut self) -> Res<()> {
        match tokio::fs::metadata(&self.path).await {
            Ok(meta) if self.file_id == Some(file_identity(&meta)) && meta.len() == self.offset => {
                return Ok(());
            }
            Ok(_) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {
                self.reset();
                return Ok(());
            }
            Err(_) => return Err(Error::Unproved),
        }
        self.read_delta().await
    }

    async fn read_delta(&mut self) -> Res<()> {
        let mut file = match tokio::fs::File::open(&self.path).await {
            Ok(file) => file,
            Err(err) if err.kind() == ErrorKind::NotFound => {
                self.reset();
                return Ok(());
            }
            Err(_) => return Err(Error::Unproved),
        };
        let meta = file.metadata().await.map_err(unproved)?;
        let current_id = file_identity(&meta);
        let len = meta.len();
        if self.file_id.is_some_and(|prev| prev != current_id) || len < self.offset {
            self.reset();
        }
        self.file_id = Some(current_id);
        if len == self.offset {
            return Ok(());
        }
        file.seek(SeekFrom::Start(self.offset))
            .await
            .map_err(unproved)?;
        let mut buf = Vec::new();
        file.read_to_end(&mut buf).await.map_err(unproved)?;
        self.ingest_complete_lines(&buf);
        Ok(())
    }

    fn ingest_complete_lines(&mut self, buf: &[u8]) {
        let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
            return;
        };
        let parsed = buf[..=last_nl]
            .split(|&b| b == b'\n')
            .filter(|line| !line.iter().all(u8::is_ascii_whitespace))
            .filter_map(|line| serde_json::from_slice::<WalLedgerEntry>(line).ok());
        for entry in parsed {
            self.latest.insert(entry.name.clone(), entry);
        }
        self.offset = self.offset.saturating_add((last_nl + 1) as u64);
    }

    pub(super) fn covers(
        &self,
        bounds: BaseBounds,
        target: u64,
        timeline: i64,
        sysid: &str,
    ) -> Option<(String, Option<String>)> {
        if !bounds.allows_target(target) {
            return None;
        }
        let mut segments: Vec<WalRange<'_>> = self
            .latest
            .values()
            .filter_map(|entry| valid_wal_range(entry, timeline, sysid))
            .collect();
        segments.sort_unstable_by(|a, b| {
            a.start
                .cmp(&b.start)
                .then(a.end.cmp(&b.end))
                .then(a.name.cmp(b.name))
        });
        walk_contiguous_coverage(&segments, bounds.start_lsn, target)
    }
}

fn valid_wal_range<'a>(
    entry: &'a WalLedgerEntry,
    timeline: i64,
    sysid: &str,
) -> Option<WalRange<'a>> {
    if entry.kind != "wal"
        || entry.timeline != Some(timeline)
        || entry.system_identifier.as_deref() != Some(sysid)
    {
        return None;
    }
    let start = entry.start_lsn.as_deref().and_then(parse_lsn)?;
    let end = wal_entry_end(entry, start)?;
    Some(WalRange {
        start,
        end,
        name: &entry.name,
        sealed_at: entry.sealed_at.as_deref(),
    })
}

fn wal_entry_end(entry: &WalLedgerEntry, start: u64) -> Option<u64> {
    match entry.end_lsn.as_deref() {
        Some(raw) => parse_lsn(raw).filter(|&end| end > start),
        None => start.checked_add(WAL_SEGMENT_BYTES),
    }
}

fn walk_contiguous_coverage(
    segments: &[WalRange<'_>],
    base_start: u64,
    target: u64,
) -> Option<(String, Option<String>)> {
    let mut cursor = base_start;
    for seg in segments {
        if seg.end <= cursor {
            continue;
        }
        if seg.start > cursor {
            return None;
        }
        if seg.start <= target && target < seg.end {
            return Some((seg.name.to_owned(), seg.sealed_at.map(str::to_owned)));
        }
        cursor = seg.end;
    }
    None
}
