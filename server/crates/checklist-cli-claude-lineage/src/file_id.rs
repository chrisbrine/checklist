//! Platform file identity `(dev, ino)` on Unix and `(volume_serial, file_index)` on Windows.

use std::{
    fs::File,
    io,
    path::Path,
    time::SystemTime,
};

#[cfg(unix)]
pub(crate) fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}

#[cfg(unix)]
pub(crate) fn dir_identity_and_mtime(dir: &Path) -> io::Result<((u64, u64), SystemTime)> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(dir)?;
    Ok(((m.dev(), m.ino()), m.modified()?))
}

#[cfg(windows)]
pub(crate) fn file_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    win_handle_identity(file.as_raw_handle())
}

#[cfg(windows)]
pub(crate) fn dir_identity_and_mtime(dir: &Path) -> io::Result<((u64, u64), SystemTime)> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(dir)?;
    let id = file_identity(&file)?;
    let mtime = file.metadata()?.modified()?;
    Ok((id, mtime))
}

#[cfg(windows)]
fn win_handle_identity(handle: *mut std::ffi::c_void) -> io::Result<(u64, u64)> {
    #[repr(C)]
    #[derive(Default)]
    struct RawInfo {
        attrs: u32,
        ctime: [u32; 2],
        atime: [u32; 2],
        wtime: [u32; 2],
        vol: u32,
        size_hi: u32,
        size_lo: u32,
        links: u32,
        idx_hi: u32,
        idx_lo: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandle(h: *mut std::ffi::c_void, info: *mut RawInfo) -> i32;
    }
    let mut info = RawInfo::default();
    // SAFETY: `handle` is open and `info` has exact `BY_HANDLE_FILE_INFORMATION` layout.
    if unsafe { GetFileInformationByHandle(handle, &raw mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((
        u64::from(info.vol),
        (u64::from(info.idx_hi) << 32) | u64::from(info.idx_lo),
    ))
}
