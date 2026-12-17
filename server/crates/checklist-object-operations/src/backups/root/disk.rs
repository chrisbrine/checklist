use super::{Error, Res, unproved};
use std::ffi::CStr;
use std::fs::{File as StdFile, OpenOptions};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::{io::ErrorKind, path::Path};

const DIRECTORY: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
const READ_FILE: libc::c_int = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW;
const NEW_FILE: libc::c_int = libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_NOFOLLOW;

pub(super) fn open_private_directory(path: &Path) -> Res<StdFile> {
    if !path.is_absolute() {
        return Err(Error::Forbidden);
    }
    let dir = OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY)
        .open(path)
        .map_err(unproved)?;
    require_private(&dir, None, true)?;
    Ok(dir)
}
pub(super) fn require_private(file: &StdFile, parent: Option<&StdFile>, dir: bool) -> Res<()> {
    let meta = file.metadata().map_err(unproved)?;
    let valid = if dir { meta.is_dir() } else { meta.is_file() };
    let pdev = parent
        .map(StdFile::metadata)
        .transpose()
        .map_err(unproved)?;
    if !valid
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || pdev.is_some_and(|d| d.dev() != meta.dev())
    {
        return Err(Error::Forbidden);
    }
    Ok(())
}
fn open_at(
    p: &StdFile,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> std::io::Result<StdFile> {
    let flags = flags | libc::O_CLOEXEC;
    #[cfg(target_os = "linux")]
    let fd = {
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        (how.flags, how.mode) = (flags as u64, mode.into());
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
        let sz = std::mem::size_of_val(&how);
        unsafe {
            libc::syscall(libc::SYS_openat2, p.as_raw_fd(), name.as_ptr(), &how, sz) as libc::c_int
        }
    };
    #[cfg(not(target_os = "linux"))]
    let fd = unsafe { libc::openat(p.as_raw_fd(), name.as_ptr(), flags, mode as libc::c_int) };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(unsafe { StdFile::from_raw_fd(fd) })
    }
}
pub(super) fn directory_at(parent: &StdFile, part: &CStr, create: bool) -> Res<Option<StdFile>> {
    if create
        && unsafe { libc::mkdirat(parent.as_raw_fd(), part.as_ptr(), 0o700) } != 0
        && std::io::Error::last_os_error().kind() != ErrorKind::AlreadyExists
    {
        return Err(Error::Unproved);
    }
    checked_open_at(parent, part, DIRECTORY, true)
}
pub(super) fn file_at(parent: &StdFile, name: &CStr) -> Res<Option<StdFile>> {
    checked_open_at(parent, name, READ_FILE, false)
}
fn checked_open_at(
    p: &StdFile,
    name: &CStr,
    flags: libc::c_int,
    dir: bool,
) -> Res<Option<StdFile>> {
    match open_at(p, name, flags, 0) {
        Ok(file) => {
            require_private(&file, Some(p), dir)?;
            Ok(Some(file))
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Unproved),
    }
}
pub(super) fn new_file_at(parent: &StdFile, name: &CStr) -> Res<StdFile> {
    open_at(parent, name, NEW_FILE, 0o600).map_err(unproved)
}
pub(super) fn open_read(path: &Path) -> Res<StdFile> {
    OpenOptions::new()
        .read(true)
        .custom_flags(READ_FILE)
        .open(path)
        .map_err(unproved)
}
pub(super) fn remove_file(parent: &StdFile, name: &CStr) -> Res<()> {
    if file_at(parent, name)?.is_some() {
        unlink_at(parent, name, 0)?;
    }
    Ok(())
}
pub(super) fn unlink_at(parent: &StdFile, name: &CStr, flags: libc::c_int) -> Res<()> {
    check_zero(unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) })
}
pub(super) fn rename_file(parent: &StdFile, from: &CStr, to: &CStr) -> Res<()> {
    let fd = parent.as_raw_fd();
    check_zero(unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) })
}
fn check_zero(code: libc::c_int) -> Res<()> {
    (code == 0).then_some(()).ok_or(Error::Unproved)
}
pub(super) fn last_parent(parents: &[StdFile]) -> &StdFile {
    parents
        .last()
        .expect("backup locator has parent directories")
}
pub(super) fn clone_or_copy_file(src: &StdFile, mut dst: &StdFile) -> Res<bool> {
    #[cfg(target_os = "linux")]
    {
        const FICLONE: libc::Ioctl = 0x4004_9409 as libc::Ioctl;
        if unsafe { libc::ioctl(dst.as_raw_fd(), FICLONE, src.as_raw_fd()) } == 0 {
            return Ok(true);
        }
    }
    let mut reader = std::io::BufReader::with_capacity(64 * 1024, src);
    std::io::copy(&mut reader, &mut dst).map_err(unproved)?;
    evict_page_cache(src);
    Ok(false)
}
pub(super) fn sync(file: &StdFile) -> Res<()> {
    file.sync_all().map_err(unproved)
}
pub(super) fn sync_fs(directory: &StdFile) -> Res<()> {
    #[cfg(target_os = "linux")]
    return check_zero(unsafe { libc::syncfs(directory.as_raw_fd()) });
    #[cfg(not(target_os = "linux"))]
    sync(directory)
}
pub(super) fn sync_batch(directory: &StdFile, files: &[StdFile]) -> Res<()> {
    if files.is_empty() {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        sync_fs(directory)?;
        files.iter().for_each(evict_page_cache);
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = directory;
        files.iter().try_for_each(sync)?;
    }
    Ok(())
}
pub fn evict_page_cache(file: &impl AsRawFd) {
    #[cfg(target_os = "linux")]
    let _ = unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    #[cfg(not(target_os = "linux"))]
    let _ = file;
}
pub(super) fn sync_parents(root: &StdFile, parents: &[StdFile]) -> Res<()> {
    parents.iter().rev().try_for_each(sync)?;
    sync(root)
}
pub(super) async fn disk<T: Send + 'static>(
    work: impl FnOnce() -> Res<T> + Send + 'static,
) -> Res<T> {
    tokio::task::spawn_blocking(work).await.map_err(unproved)?
}
