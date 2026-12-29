//! Host-verified compaction lineage resolution for Claude transcripts (CL-839).

use crate::{
    MAX_DIR_ENTRIES, file_id,
    parent::{cached_fork_parent, inspect_parent, matches_parent, read_exact_slice},
    scan::{ChildCompaction, inspect_child},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{Mutex, OnceLock},
    time::SystemTime,
};
use uuid::Uuid;

const MAX_HOPS: usize = 16;
const MAX_CACHE_ENTRIES: usize = 256;

#[derive(Clone)]
struct CachedHop {
    child_id: Uuid,
    parent_id: Uuid,
    parent_meta: FileStamp,
    prefix_end: u64,
    boundary_offset: u64,
    boundary_bytes: Vec<u8>,
    dir_mtime: SystemTime,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp(u64, u64, u64, SystemTime);

impl FileStamp {
    fn of(file: &File) -> io::Result<Self> {
        let m = file.metadata()?;
        Ok(Self(m.dev(), m.ino(), m.len(), m.modified()?))
    }
}

type CacheKey = ((u64, u64), (u64, u64));

fn cache() -> &'static Mutex<BTreeMap<CacheKey, CachedHop>> {
    static CACHE: OnceLock<Mutex<BTreeMap<CacheKey, CachedHop>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Walk verified background-compaction hops `child -> parent -> ... -> root`,
/// failing closed to the oldest verified ancestor on any ambiguity or mismatch.
pub fn resolve_root(open: &impl Fn(&Path) -> Option<File>, dir: &Path, start: Uuid) -> Uuid {
    let (mut current, mut visited) = (start, BTreeSet::from([start]));
    for _ in 0..MAX_HOPS {
        let Some(parent) = verify_hop(open, dir, current) else {
            break;
        };
        if !visited.insert(parent) {
            return start;
        }
        current = parent;
    }
    current
}

fn verify_hop(open: &impl Fn(&Path) -> Option<File>, dir: &Path, child_id: Uuid) -> Option<Uuid> {
    let dir_meta = fs::metadata(dir).ok()?;
    let (dir_id, dir_mtime) = ((dir_meta.dev(), dir_meta.ino()), dir_meta.modified().ok()?);
    let mut child_file = open_regular(open, &dir.join(format!("{child_id}.jsonl")))?;
    let child_stamp = FileStamp::of(&child_file).ok()?;
    let key = (dir_id, (child_stamp.0, child_stamp.1));
    if let Some(p) = try_cached_hop(
        open,
        dir,
        key,
        (&mut child_file, child_id, child_stamp.2, dir_mtime),
    ) {
        return Some(p);
    }
    let (child, parent_meta) = inspect_and_match_hop(open, dir, &mut child_file, child_id)?;
    remember_hop(
        &mut child_file,
        key,
        (child_id, &child, parent_meta, dir_mtime),
    );
    Some(child.parent_id)
}

fn inspect_and_match_hop(
    open: &impl Fn(&Path) -> Option<File>,
    dir: &Path,
    child_file: &mut File,
    child_id: Uuid,
) -> Option<(ChildCompaction, FileStamp)> {
    cached_fork_parent(child_file, child_id).ok()??;
    let child = inspect_child(child_file, child_id).ok()??;
    let mut parent_file = open_regular(open, &dir.join(format!("{}.jsonl", child.parent_id)))?;
    let parent_meta = FileStamp::of(&parent_file).ok()?;
    let wanted: Vec<&str> = child.tail_forks.iter().map(|s| s.uuid.as_str()).collect();
    let parent = inspect_parent(&mut parent_file, child.parent_id, &wanted).ok()??;
    if !matches_parent(&child, &parent) || !unique_successor(open, dir, child.parent_id, child_id) {
        return None;
    }
    Some((child, parent_meta))
}

fn try_cached_hop(
    open: &impl Fn(&Path) -> Option<File>,
    dir: &Path,
    key: CacheKey,
    (child_file, child_id, child_len, dir_mtime): (&mut File, Uuid, u64, SystemTime),
) -> Option<Uuid> {
    let entry = cache().lock().ok()?.get(&key)?.clone();
    if !cached_files_match(open, dir, child_file, &entry, child_id, child_len) {
        return None;
    }
    if entry.dir_mtime != dir_mtime
        && !revalidate_dir_cache(open, dir, key, &entry, child_id, dir_mtime)
    {
        return None;
    }
    Some(entry.parent_id)
}

fn cached_files_match(
    open: &impl Fn(&Path) -> Option<File>,
    dir: &Path,
    child_file: &mut File,
    entry: &CachedHop,
    child_id: Uuid,
    child_len: u64,
) -> bool {
    if entry.child_id != child_id || child_len < entry.prefix_end {
        return false;
    }
    let Some(parent_file) = open_regular(open, &dir.join(format!("{}.jsonl", entry.parent_id)))
    else {
        return false;
    };
    FileStamp::of(&parent_file).ok() == Some(entry.parent_meta)
        && read_exact_slice(
            child_file,
            entry.boundary_offset,
            entry.boundary_bytes.len(),
        )
        .ok()
        .is_some_and(|bytes| bytes == entry.boundary_bytes)
}

fn revalidate_dir_cache(
    open: &impl Fn(&Path) -> Option<File>,
    dir: &Path,
    key: CacheKey,
    entry: &CachedHop,
    child_id: Uuid,
    dir_mtime: SystemTime,
) -> bool {
    if !unique_successor(open, dir, entry.parent_id, child_id) {
        return false;
    }
    if let Ok(mut guard) = cache().lock()
        && let Some(slot) = guard.get_mut(&key)
    {
        slot.dir_mtime = dir_mtime;
    }
    true
}

fn remember_hop(
    child_file: &mut File,
    key: CacheKey,
    (child_id, child, parent_meta, dir_mtime): (Uuid, &ChildCompaction, FileStamp, SystemTime),
) {
    let Ok(boundary_bytes) =
        read_exact_slice(child_file, child.boundary_offset, child.boundary_len)
    else {
        return;
    };
    let Ok(mut guard) = cache().lock() else {
        return;
    };
    if guard.len() >= MAX_CACHE_ENTRIES && !guard.contains_key(&key) {
        guard.clear();
    }
    let hop = CachedHop {
        child_id,
        parent_id: child.parent_id,
        parent_meta,
        prefix_end: child.prefix_end,
        boundary_offset: child.boundary_offset,
        boundary_bytes,
        dir_mtime,
    };
    guard.insert(key, hop);
}

fn unique_successor(
    open: &impl Fn(&Path) -> Option<File>,
    dir: &Path,
    parent_id: Uuid,
    child_id: Uuid,
) -> bool {
    let Ok(mut entries) = fs::read_dir(dir) else {
        return false;
    };
    for _ in 0..MAX_DIR_ENTRIES {
        let Some(entry) = entries.next() else {
            return true;
        };
        if !sibling_allows(open, dir, entry, parent_id, child_id) {
            return false;
        }
    }
    entries.next().is_none()
}

fn sibling_allows(
    open: &impl Fn(&Path) -> Option<File>,
    dir: &Path,
    entry: io::Result<fs::DirEntry>,
    parent_id: Uuid,
    child_id: Uuid,
) -> bool {
    let Ok(entry) = entry else {
        return false;
    };
    let Ok(meta) = entry.metadata() else {
        return false;
    };
    let name = entry.file_name();
    let Some(other_id) = file_id(&meta, &name) else {
        return true;
    };
    if other_id == child_id || other_id == parent_id {
        return true;
    }
    let Some(mut other_file) = open_regular(open, &dir.join(&name)) else {
        return false;
    };
    let Ok(fork_parent) = cached_fork_parent(&mut other_file, other_id) else {
        return false;
    };
    if fork_parent != Some(parent_id) {
        return true;
    }
    matches!(inspect_child(&mut other_file, other_id), Ok(None))
}

fn open_regular(open: &impl Fn(&Path) -> Option<File>, path: &Path) -> Option<File> {
    let file = open(path)?;
    file.metadata().ok()?.is_file().then_some(file)
}

#[cfg(test)]
mod tests {
    use super::inspect_child;
    use crate::parent::probe_fork_parent;
    use std::fs::{self, OpenOptions};
    use uuid::Uuid;

    #[test]
    fn write_only_fd_triggers_io_error_in_probe_and_inspect() {
        let path = std::env::temp_dir().join(format!("cl839-wronly-{}.jsonl", Uuid::new_v4()));
        fs::write(&path, b"{}\n").unwrap();
        let mut f = OpenOptions::new().write(true).open(&path).unwrap();
        let id = Uuid::new_v4();
        assert!(probe_fork_parent(&mut f, id).is_err());
        assert!(inspect_child(&mut f, id).is_err());
        let _ = fs::remove_file(&path);
    }
}
