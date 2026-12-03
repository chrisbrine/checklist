use libsqlite3_sys as ffi;
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    fs::File,
    io,
    os::unix::fs::FileExt,
    ptr, slice,
};

#[repr(C)]
pub(super) struct PinnedFile {
    base: ffi::sqlite3_file,
    source: *const File,
}

// SQLite owns the slot and calls these functions only through this VFS while
// Database borrows the source. Version 1 has no mmap or shared-memory callbacks.
static READ_ONLY: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    iVersion: 1,
    xClose: Some(close),
    xRead: Some(read),
    xWrite: Some(no_write),
    xTruncate: Some(no_truncate),
    xSync: Some(no_sync),
    xFileSize: Some(file_size),
    xLock: Some(no_lock),
    xUnlock: Some(no_lock),
    xCheckReservedLock: Some(reserved),
    xFileControl: Some(no_control),
    xSectorSize: Some(sector_size),
    xDeviceCharacteristics: Some(immutable),
    xShmMap: None,
    xShmLock: None,
    xShmBarrier: None,
    xShmUnmap: None,
    xFetch: None,
    xUnfetch: None,
};

pub(super) unsafe extern "C" fn open_capture(
    vfs: *mut ffi::sqlite3_vfs,
    name: ffi::sqlite3_filename,
    slot: *mut ffi::sqlite3_file,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    unsafe { (*slot).pMethods = ptr::null() };
    if name.is_null()
        || unsafe { CStr::from_ptr(name) } != c"/capture.sqlite"
        || flags & ffi::SQLITE_OPEN_MAIN_DB == 0
        || flags & (ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE) != 0
        || unsafe { ffi::sqlite3_uri_boolean(name, c"immutable".as_ptr(), 0) } != 1
    {
        return ffi::SQLITE_CANTOPEN;
    }
    unsafe {
        slot.cast::<PinnedFile>().write(PinnedFile {
            base: ffi::sqlite3_file {
                pMethods: &READ_ONLY,
            },
            source: (*vfs).pAppData.cast(),
        });
        if !out.is_null() {
            *out = ffi::SQLITE_OPEN_READONLY;
        }
    }
    ffi::SQLITE_OK
}

static SCRATCH: ffi::sqlite3_io_methods = ffi::sqlite3_io_methods {
    xWrite: Some(write_scratch),
    xTruncate: Some(truncate_scratch),
    xSync: Some(sync_scratch),
    xDeviceCharacteristics: Some(mutable),
    ..READ_ONLY
};

pub(super) unsafe extern "C" fn open_scratch(
    vfs: *mut ffi::sqlite3_vfs,
    name: ffi::sqlite3_filename,
    slot: *mut ffi::sqlite3_file,
    flags: c_int,
    out: *mut c_int,
) -> c_int {
    unsafe { (*slot).pMethods = ptr::null() };
    if name.is_null()
        || unsafe { CStr::from_ptr(name) } != c"/manifest-scratch.sqlite"
        || flags & ffi::SQLITE_OPEN_MAIN_DB == 0
        || flags & ffi::SQLITE_OPEN_READWRITE == 0
    {
        return ffi::SQLITE_CANTOPEN;
    }
    unsafe {
        slot.cast::<PinnedFile>().write(PinnedFile {
            base: ffi::sqlite3_file { pMethods: &SCRATCH },
            source: (*vfs).pAppData.cast(),
        });
        if !out.is_null() {
            *out = flags;
        }
    }
    ffi::SQLITE_OK
}

unsafe extern "C" fn write_scratch(
    slot: *mut ffi::sqlite3_file,
    data: *const c_void,
    len: c_int,
    offset: i64,
) -> c_int {
    if offset < 0 || len <= 0 {
        return ffi::SQLITE_IOERR_WRITE;
    }
    let file = unsafe { &*(*slot.cast::<PinnedFile>()).source };
    let bytes = unsafe { slice::from_raw_parts(data.cast(), len as usize) };
    if file.write_all_at(bytes, offset as u64).is_ok() {
        ffi::SQLITE_OK
    } else {
        ffi::SQLITE_IOERR_WRITE
    }
}

unsafe extern "C" fn truncate_scratch(slot: *mut ffi::sqlite3_file, len: i64) -> c_int {
    let file = unsafe { &*(*slot.cast::<PinnedFile>()).source };
    if len >= 0 && file.set_len(len as u64).is_ok() {
        ffi::SQLITE_OK
    } else {
        ffi::SQLITE_IOERR_TRUNCATE
    }
}

unsafe extern "C" fn sync_scratch(_: *mut ffi::sqlite3_file, _: c_int) -> c_int {
    ffi::SQLITE_OK
}

unsafe extern "C" fn mutable(_: *mut ffi::sqlite3_file) -> c_int {
    0
}

pub(super) unsafe extern "C" fn full_path(
    _: *mut ffi::sqlite3_vfs,
    name: *const c_char,
    capacity: c_int,
    out: *mut c_char,
) -> c_int {
    let name = unsafe { CStr::from_ptr(name) }.to_bytes_with_nul();
    if name.len() > capacity as usize {
        return ffi::SQLITE_CANTOPEN;
    }
    unsafe { ptr::copy_nonoverlapping(name.as_ptr().cast(), out, name.len()) };
    ffi::SQLITE_OK
}

unsafe extern "C" fn read(
    slot: *mut ffi::sqlite3_file,
    out: *mut c_void,
    len: c_int,
    offset: i64,
) -> c_int {
    if offset < 0 || len <= 0 {
        return ffi::SQLITE_IOERR_READ;
    }
    let file = unsafe { &*(*slot.cast::<PinnedFile>()).source };
    let buffer = unsafe { slice::from_raw_parts_mut(out.cast(), len as usize) };
    let mut total = 0;
    while total < buffer.len() {
        match file.read_at(&mut buffer[total..], offset as u64 + total as u64) {
            Ok(0) => {
                buffer[total..].fill(0);
                return ffi::SQLITE_IOERR_SHORT_READ;
            }
            Ok(n) => total += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return ffi::SQLITE_IOERR_READ,
        }
    }
    ffi::SQLITE_OK
}

unsafe extern "C" fn file_size(slot: *mut ffi::sqlite3_file, out: *mut i64) -> c_int {
    let file = unsafe { &*(*slot.cast::<PinnedFile>()).source };
    match file
        .metadata()
        .ok()
        .and_then(|m| i64::try_from(m.len()).ok())
    {
        Some(len) => {
            unsafe { *out = len };
            ffi::SQLITE_OK
        }
        None => ffi::SQLITE_IOERR_FSTAT,
    }
}

unsafe extern "C" fn no_access(out: *mut c_int) -> c_int {
    unsafe { *out = 0 };
    ffi::SQLITE_OK
}
pub(super) unsafe extern "C" fn no_sidecar(
    _: *mut ffi::sqlite3_vfs,
    _: *const c_char,
    _: c_int,
    out: *mut c_int,
) -> c_int {
    unsafe { no_access(out) }
}
unsafe extern "C" fn reserved(_: *mut ffi::sqlite3_file, out: *mut c_int) -> c_int {
    unsafe { no_access(out) }
}
pub(super) unsafe extern "C" fn no_delete(
    _: *mut ffi::sqlite3_vfs,
    _: *const c_char,
    _: c_int,
) -> c_int {
    ffi::SQLITE_READONLY
}
unsafe extern "C" fn no_write(
    _: *mut ffi::sqlite3_file,
    _: *const c_void,
    _: c_int,
    _: i64,
) -> c_int {
    ffi::SQLITE_READONLY
}
unsafe extern "C" fn no_truncate(_: *mut ffi::sqlite3_file, _: i64) -> c_int {
    ffi::SQLITE_READONLY
}
unsafe extern "C" fn no_sync(_: *mut ffi::sqlite3_file, _: c_int) -> c_int {
    ffi::SQLITE_READONLY
}
unsafe extern "C" fn close(_: *mut ffi::sqlite3_file) -> c_int {
    ffi::SQLITE_OK
}
unsafe extern "C" fn no_lock(_: *mut ffi::sqlite3_file, _: c_int) -> c_int {
    ffi::SQLITE_OK
}
unsafe extern "C" fn no_control(_: *mut ffi::sqlite3_file, _: c_int, _: *mut c_void) -> c_int {
    ffi::SQLITE_NOTFOUND
}
unsafe extern "C" fn sector_size(_: *mut ffi::sqlite3_file) -> c_int {
    4096
}
unsafe extern "C" fn immutable(_: *mut ffi::sqlite3_file) -> c_int {
    ffi::SQLITE_IOCAP_IMMUTABLE
}

pub(super) unsafe extern "C" fn randomness(
    _: *mut ffi::sqlite3_vfs,
    len: c_int,
    out: *mut c_char,
) -> c_int {
    if len <= 0 {
        return 0;
    }
    use ring::rand::{SecureRandom, SystemRandom};
    let bytes = unsafe { slice::from_raw_parts_mut(out.cast(), len as usize) };
    if SystemRandom::new().fill(bytes).is_ok() {
        len
    } else {
        0
    }
}

pub(super) unsafe extern "C" fn sleep(_: *mut ffi::sqlite3_vfs, micros: c_int) -> c_int {
    if micros > 0 {
        std::thread::sleep(std::time::Duration::from_micros(micros as u64));
    }
    micros.max(0)
}

pub(super) unsafe extern "C" fn current_time(_: *mut ffi::sqlite3_vfs, julian: *mut f64) -> c_int {
    unsafe {
        *julian = 2_440_587.5 + time::OffsetDateTime::now_utc().unix_timestamp() as f64 / 86_400.0
    };
    ffi::SQLITE_OK
}
