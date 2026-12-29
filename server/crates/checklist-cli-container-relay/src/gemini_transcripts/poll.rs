//! Per-poll `(dev, ino, mtime, len)` tracking to skip unchanged Antigravity transcripts.
use super::{CallTarget, TranscriptFile, TranscriptMatch, check_deadline, transcript_match};
use crate::Refusal;
use std::collections::BTreeMap;
use std::fs::File;
use std::io;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::time::{Instant, SystemTime};
use uuid::Uuid;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct FileStamp {
    pub(super) dev: u64,
    pub(super) ino: u64,
    pub(super) mtime: SystemTime,
    pub(super) len: u64,
}
impl FileStamp {
    pub(super) fn of(file: &File) -> Option<Self> {
        let m = file.metadata().ok()?;
        let mtime = m.modified().ok()?;
        #[cfg(unix)]
        let (dev, ino, len) = (m.dev(), m.ino(), m.len());
        #[cfg(windows)]
        let (dev, ino, len) = checklist_client::transport::win32::fs::file_info(file)
            .ok()
            .map(|i| (i.volume_serial, i.file_index, i.size))?;
        Some(Self { dev, ino, mtime, len })
    }
}
pub(super) struct PollState {
    compact: Option<FileStamp>,
    full: Option<FileStamp>,
    needs_full: bool,
    matched: Option<TranscriptMatch>,
}
pub(super) fn scan_held(
    held: &[Uuid],
    open: &impl Fn(Uuid, TranscriptFile) -> io::Result<File>,
    target: &CallTarget<'_>,
    deadline: Option<Instant>,
    cache: &mut BTreeMap<Uuid, PollState>,
) -> Result<Vec<(Uuid, TranscriptMatch)>, Refusal> {
    let mut matches = Vec::new();
    for &id in held {
        check_deadline(deadline)?;
        if let Some(m) = cached_match(id, open, target, deadline, cache)? {
            matches.push((id, m));
        }
    }
    check_deadline(deadline)?;
    Ok(matches)
}
fn cached_match(
    id: Uuid,
    open: &impl Fn(Uuid, TranscriptFile) -> io::Result<File>,
    target: &CallTarget<'_>,
    deadline: Option<Instant>,
    cache: &mut BTreeMap<Uuid, PollState>,
) -> Result<Option<TranscriptMatch>, Refusal> {
    check_deadline(deadline)?;
    let opened = open(id, TranscriptFile::Compact).ok();
    let Some((mut file, stamp)) = opened.and_then(|f| FileStamp::of(&f).map(|s| (f, s))) else {
        cache.remove(&id);
        return Ok(None);
    };
    if let Some(prev) = cache.get(&id)
        && prev.compact == Some(stamp)
    {
        let full_ok = !prev.needs_full
            || open(id, TranscriptFile::Full)
                .ok()
                .and_then(|f| FileStamp::of(&f))
                == prev.full;
        if full_ok {
            return Ok(prev.matched.clone());
        }
    }
    let (matched, needs_full, full) =
        transcript_match(id, &mut file, stamp, open, target, deadline)?;
    let state = PollState {
        compact: Some(stamp),
        full,
        needs_full,
        matched: matched.clone(),
    };
    cache.insert(id, state);
    Ok(matched)
}
