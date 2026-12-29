//! Bounded parent-tail scanning filtered to the child's `tail_forks` UUIDs.

use super::{ForkProbe, probe_fork_parent};
use crate::scan::{
    EventStamp, LineRead, is_non_bg_title, line_identity_ok, parse_nonblank, read_bounded_line,
};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
    sync::{Mutex, OnceLock},
};
use uuid::Uuid;

pub(super) const SMALL_TAIL: u64 = 4 * 1024 * 1024;
const LARGE_TAIL: u64 = 16 * 1024 * 1024;
const MAX_FORK_CACHE_ENTRIES: usize = 4096;

#[derive(Clone, Copy)]
struct CachedForkParent {
    expected_id: Uuid,
    fork_parent: Option<Uuid>,
    header_end: u64,
}

fn fork_cache() -> &'static Mutex<BTreeMap<(u64, u64), CachedForkParent>> {
    static CACHE: OnceLock<Mutex<BTreeMap<(u64, u64), CachedForkParent>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

pub(crate) fn cached_fork_parent(file: &mut File, expected_id: Uuid) -> io::Result<Option<Uuid>> {
    let meta = file.metadata()?;
    let (id, len) = ((meta.dev(), meta.ino()), meta.len());
    if let Ok(guard) = fork_cache().lock()
        && let Some(hit) = guard.get(&id)
        && hit.expected_id == expected_id
        && len >= hit.header_end
    {
        return Ok(hit.fork_parent);
    }
    match probe_fork_parent(file, expected_id)? {
        ForkProbe::Decided {
            fork_parent,
            header_end,
        } => {
            store_fork_parent(id, expected_id, fork_parent, header_end);
            Ok(fork_parent)
        }
        ForkProbe::Undecided => Ok(None),
    }
}

fn store_fork_parent(
    id: (u64, u64),
    expected_id: Uuid,
    fork_parent: Option<Uuid>,
    header_end: u64,
) {
    let Ok(mut guard) = fork_cache().lock() else {
        return;
    };
    if guard.len() >= MAX_FORK_CACHE_ENTRIES && !guard.contains_key(&id) {
        guard.clear();
    }
    guard.insert(
        id,
        CachedForkParent {
            expected_id,
            fork_parent,
            header_end,
        },
    );
}

pub(super) type ParentTail = (EventStamp, Vec<EventStamp>, usize, bool);

struct TailAcc<'a> {
    wanted: &'a [&'a str],
    last: Option<EventStamp>,
    stamps: Vec<EventStamp>,
    distinct: Vec<String>,
    titled: bool,
}

pub(super) fn read_bounded_parent_tail(
    file: &mut File,
    expected: &str,
    file_len: u64,
    tail_complete: bool,
    wanted: &[&str],
) -> io::Result<Option<ParentTail>> {
    if tail_complete {
        return read_parent_tail(file, expected, 0, wanted);
    }
    match read_parent_tail(file, expected, file_len.saturating_sub(SMALL_TAIL), wanted)? {
        Some(found) => Ok(Some(found)),
        None => read_parent_tail(file, expected, file_len.saturating_sub(LARGE_TAIL), wanted),
    }
}

fn read_parent_tail(
    file: &mut File,
    expected: &str,
    start: u64,
    wanted: &[&str],
) -> io::Result<Option<ParentTail>> {
    file.seek(SeekFrom::Start(start))?;
    let (mut reader, mut buf) = (BufReader::new(file), Vec::new());
    if start > 0 && !matches!(read_bounded_line(&mut reader, &mut buf)?, LineRead::Line(_)) {
        return Ok(None);
    }
    let mut acc = TailAcc {
        wanted,
        last: None,
        stamps: Vec::with_capacity(wanted.len()),
        distinct: Vec::with_capacity(wanted.len()),
        titled: false,
    };
    loop {
        match read_bounded_line(&mut reader, &mut buf)? {
            LineRead::Eof => break,
            LineRead::TooLong => return Ok(None),
            LineRead::Line(_) => {}
        }
        if !record_parent_tail_line(&buf, expected, &mut acc) {
            return Ok(None);
        }
    }
    let unique = acc.distinct.len();
    Ok(acc.last.map(|end| (end, acc.stamps, unique, acc.titled)))
}

fn record_parent_tail_line(buf: &[u8], expected: &str, acc: &mut TailAcc<'_>) -> bool {
    let Some(parsed) = parse_nonblank(buf) else {
        return true;
    };
    let Some(line) = parsed.filter(|l| line_identity_ok(l, expected)) else {
        return false;
    };
    acc.titled |= is_non_bg_title(&line);
    if let Some(uuid) = line.uuid.filter(|u| !u.is_empty()) {
        record_tail_uuid(acc, uuid, line.kind);
    }
    true
}

fn record_tail_uuid(acc: &mut TailAcc<'_>, uuid: String, kind: Option<String>) {
    if acc.distinct.len() < acc.wanted.len() && !acc.distinct.contains(&uuid) {
        acc.distinct.push(uuid.clone());
    }
    let stamp = EventStamp { uuid, kind };
    if acc.wanted.contains(&stamp.uuid.as_str()) {
        match acc.stamps.iter_mut().find(|s| s.uuid == stamp.uuid) {
            Some(slot) => *slot = stamp.clone(),
            None => acc.stamps.push(stamp.clone()),
        }
    }
    acc.last = Some(stamp);
}

#[cfg(test)]
mod tests {
    use super::cached_fork_parent;
    use std::{
        fs::{self, File},
        io::Seek,
    };
    use uuid::Uuid;

    #[test]
    fn fork_parent_cache_skips_rereading_immutable_header() {
        let path = std::env::temp_dir().join(format!("cl1009-fork-{}.jsonl", Uuid::new_v4()));
        let (parent, child) = (Uuid::new_v4(), Uuid::new_v4());
        let line = format!(
            "{{\"sessionId\":\"{child}\",\"uuid\":\"ev-1\",\"forkedFrom\":{{\"sessionId\":\"{parent}\",\"messageUuid\":\"m-1\"}}}}\n"
        );
        fs::write(&path, line.as_bytes()).unwrap();
        let mut f1 = File::open(&path).unwrap();
        assert_eq!(cached_fork_parent(&mut f1, child).unwrap(), Some(parent));
        assert!(f1.stream_position().unwrap() > 0);
        let mut f2 = File::open(&path).unwrap();
        assert_eq!(cached_fork_parent(&mut f2, child).unwrap(), Some(parent));
        assert_eq!(f2.stream_position().unwrap(), 0);
        let _ = fs::remove_file(&path);
    }
}
