//! Bounded `(dev, ino)` rollout cache keyed by `(len, mtime, ctime)` revision.

use std::{
    collections::BTreeMap,
    fs::Metadata,
    os::unix::fs::MetadataExt,
    sync::{Mutex, OnceLock, PoisonError},
};
use uuid::Uuid;

const MAX_CACHE_ENTRIES: usize = 256;

pub(crate) type FileRev = (u64, i64, i64, i64, i64);

struct CachedRollout {
    thread: Uuid,
    rev: FileRev,
    effective_cwd: String,
}

fn rollout_cache() -> &'static Mutex<BTreeMap<(u64, u64), CachedRollout>> {
    static CACHE: OnceLock<Mutex<BTreeMap<(u64, u64), CachedRollout>>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub(crate) fn identity(meta: &Metadata) -> (u64, u64) {
    (meta.dev(), meta.ino())
}

pub(crate) fn revision(meta: &Metadata) -> FileRev {
    (
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

pub(crate) fn cached_cwd(meta: &Metadata, thread: Uuid) -> Option<String> {
    let guard = rollout_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard
        .get(&identity(meta))
        .filter(|entry| entry.thread == thread && entry.rev == revision(meta))
        .map(|entry| entry.effective_cwd.clone())
}

pub(crate) fn remember_cwd(meta: &Metadata, thread: Uuid, effective_cwd: String) {
    let key = identity(meta);
    let mut guard = rollout_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if guard.len() >= MAX_CACHE_ENTRIES && !guard.contains_key(&key) {
        guard.clear();
    }
    guard.insert(
        key,
        CachedRollout {
            thread,
            rev: revision(meta),
            effective_cwd,
        },
    );
}
