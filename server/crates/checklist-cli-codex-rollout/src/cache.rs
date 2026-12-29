//! Bounded file-identity rollout cache keyed by `(len, mtime, ctime)` revision.

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;
use std::{
    collections::BTreeMap,
    fs::{File, Metadata},
    io,
    path::Path,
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

#[cfg(unix)]
pub(crate) fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    file.metadata().map(|m| (m.dev(), m.ino()))
}

#[cfg(unix)]
pub(crate) fn path_identity(path: &Path) -> io::Result<(u64, u64)> {
    std::fs::metadata(path).map(|m| (m.dev(), m.ino()))
}

#[cfg(windows)]
pub(crate) fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(h: *mut std::ffi::c_void, out: *mut u32) -> i32;
    }
    // `BY_HANDLE_FILE_INFORMATION` consists of 13 `u32` fields (52 bytes):
    // word 7 = dwVolumeSerialNumber, word 11 = nFileIndexHigh, word 12 = nFileIndexLow.
    let mut words = [0u32; 13];
    // SAFETY: `file` is open and `words` matches the 52-byte, 4-byte-aligned Win32 struct.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), words.as_mut_ptr()) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let serial = u64::from(words[7]);
    let index = (u64::from(words[11]) << 32) | u64::from(words[12]);
    Ok((serial, index))
}

#[cfg(windows)]
pub(crate) fn path_identity(path: &Path) -> io::Result<(u64, u64)> {
    file_identity(&File::open(path)?)
}

#[cfg(unix)]
pub(crate) fn revision(meta: &Metadata) -> FileRev {
    use std::os::unix::fs::MetadataExt;
    (
        meta.len(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

#[cfg(windows)]
pub(crate) fn revision(meta: &Metadata) -> FileRev {
    use std::os::windows::fs::MetadataExt;
    (
        meta.len(),
        meta.last_write_time().cast_signed(),
        0,
        meta.creation_time().cast_signed(),
        0,
    )
}

pub(crate) fn cached_cwd(id: (u64, u64), meta: &Metadata, thread: Uuid) -> Option<String> {
    let guard = rollout_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    guard
        .get(&id)
        .filter(|entry| entry.thread == thread && entry.rev == revision(meta))
        .map(|entry| entry.effective_cwd.clone())
}

pub(crate) fn remember_cwd(id: (u64, u64), meta: &Metadata, thread: Uuid, effective_cwd: String) {
    let mut guard = rollout_cache()
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if guard.len() >= MAX_CACHE_ENTRIES && !guard.contains_key(&id) {
        guard.clear();
    }
    guard.insert(
        id,
        CachedRollout {
            thread,
            rev: revision(meta),
            effective_cwd,
        },
    );
}
