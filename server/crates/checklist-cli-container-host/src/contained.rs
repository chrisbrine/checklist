//! Open a container path for root without leaving the container root.

use std::{
    ffi::CString,
    io,
    mem::size_of,
    os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
    path::{Path, PathBuf},
};

/// Open the directory `path` (a container path) inside the root of the process at `root`
/// (`/proc/<pid>/root`). The kernel refuses any symlink or magic link on the way.
pub fn open_dir(root: &Path, path: &str) -> io::Result<OwnedFd> {
    let base = std::fs::File::open(root)?;
    let resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    open_at(
        base.as_fd(),
        path.trim_start_matches('/'),
        libc::O_RDONLY | libc::O_DIRECTORY,
        resolve,
    )
}

/// `openat2` of `path` from `base` with `flags` (and `O_CLOEXEC`) and the `resolve` rules.
pub fn open_at(base: BorrowedFd<'_>, path: &str, flags: i32, resolve: u64) -> io::Result<OwnedFd> {
    let relative = CString::new(path).map_err(io::Error::other)?;
    // SAFETY: all-zero is a valid open_how; the struct is non-exhaustive in libc.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (flags | libc::O_CLOEXEC) as u64;
    how.resolve = resolve;
    // SAFETY: the base descriptor, path and open_how stay live for the call.
    let fd = unsafe {
        libc::syscall(
            libc::SYS_openat2,
            base.as_raw_fd(),
            relative.as_ptr(),
            &raw const how,
            size_of::<libc::open_how>(),
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat2 returned a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd as i32) })
}

/// The host path of an open directory descriptor, for listing and `O_NOFOLLOW` opens.
pub fn descriptor_path(fd: &OwnedFd) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", fd.as_raw_fd()))
}
