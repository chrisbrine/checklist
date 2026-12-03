use super::Error;
use std::{
    ffi::CStr,
    fs::{File as StdFile, OpenOptions},
    io::ErrorKind,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::Path,
};

const DIRECTORY: libc::c_int = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW;
pub(super) const READ_FILE: libc::c_int = libc::O_RDONLY | libc::O_NONBLOCK | libc::O_NOFOLLOW;
const NEW_FILE: libc::c_int = libc::O_CREAT | libc::O_EXCL | libc::O_RDWR | libc::O_NOFOLLOW;

pub(super) fn open_private_directory(path: &Path) -> Result<StdFile, Error> {
    if !path.is_absolute() {
        return Err(Error::Forbidden);
    }
    let directory = OpenOptions::new()
        .read(true)
        .custom_flags(DIRECTORY)
        .open(path)
        .map_err(|_| Error::Unproved)?;
    require_private(&directory, None, true)?;
    Ok(directory)
}

pub(super) fn require_private(
    file: &StdFile,
    parent: Option<&StdFile>,
    directory: bool,
) -> Result<(), Error> {
    let metadata = file.metadata().map_err(|_| Error::Unproved)?;
    let valid_kind = if directory {
        metadata.is_dir()
    } else {
        metadata.is_file()
    };
    if !valid_kind
        || metadata.uid() != unsafe { libc::geteuid() }
        || metadata.mode() & 0o077 != 0
        || parent
            .map(|dir| dir.metadata())
            .transpose()
            .map_err(|_| Error::Unproved)?
            .is_some_and(|dir| dir.dev() != metadata.dev())
    {
        return Err(Error::Forbidden);
    }
    Ok(())
}

fn open_at(
    parent: &StdFile,
    name: &CStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> std::io::Result<StdFile> {
    let flags = flags | libc::O_CLOEXEC;
    #[cfg(target_os = "linux")]
    let fd = {
        // Linux also rejects same-device bind mounts (st_dev alone cannot).
        // Zero initialization sets all fields of this extensible kernel ABI.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = flags as u64;
        how.mode = mode.into();
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
        unsafe {
            libc::syscall(
                libc::SYS_openat2,
                parent.as_raw_fd(),
                name.as_ptr(),
                &how,
                std::mem::size_of_val(&how),
            ) as libc::c_int
        }
    };
    #[cfg(not(target_os = "linux"))]
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            name.as_ptr(),
            flags,
            mode as libc::c_int,
        )
    };
    if fd < 0 {
        Err(std::io::Error::last_os_error())
    } else {
        // openat/openat2 returned a new descriptor with close-on-exec.
        Ok(unsafe { StdFile::from_raw_fd(fd) })
    }
}

pub(super) fn directory_at(
    parent: &StdFile,
    part: &CStr,
    create: bool,
) -> Result<Option<StdFile>, Error> {
    if create
        && unsafe { libc::mkdirat(parent.as_raw_fd(), part.as_ptr(), 0o700) } != 0
        && std::io::Error::last_os_error().kind() != ErrorKind::AlreadyExists
    {
        return Err(Error::Unproved);
    }
    checked_open_at(parent, part, DIRECTORY, true)
}

pub(super) fn file_at(parent: &StdFile, name: &CStr) -> Result<Option<StdFile>, Error> {
    checked_open_at(parent, name, READ_FILE, false)
}

fn checked_open_at(
    parent: &StdFile,
    name: &CStr,
    flags: libc::c_int,
    directory: bool,
) -> Result<Option<StdFile>, Error> {
    match open_at(parent, name, flags, 0) {
        Ok(file) => {
            require_private(&file, Some(parent), directory)?;
            Ok(Some(file))
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Error::Unproved),
    }
}

pub(super) fn new_file_at(parent: &StdFile, name: &CStr) -> Result<StdFile, Error> {
    open_at(parent, name, NEW_FILE, 0o600).map_err(|_| Error::Unproved)
}

pub(super) fn remove_file(parent: &StdFile, name: &CStr) -> Result<(), Error> {
    if file_at(parent, name)?.is_some() {
        unlink_at(parent, name, 0)?;
    }
    Ok(())
}

pub(super) fn unlink_at(parent: &StdFile, name: &CStr, flags: libc::c_int) -> Result<(), Error> {
    // The single-component name resolves only under the opened parent.
    if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), flags) } != 0 {
        return Err(Error::Unproved);
    }
    Ok(())
}

pub(super) fn rename_file(parent: &StdFile, from: &CStr, to: &CStr) -> Result<(), Error> {
    let fd = parent.as_raw_fd();
    if unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) } != 0 {
        return Err(Error::Unproved);
    }
    Ok(())
}

pub(super) fn last_parent(parents: &[StdFile]) -> &StdFile {
    parents.last().expect("backup locator has four parents")
}

pub(super) fn sync(file: &StdFile) -> Result<(), Error> {
    file.sync_all().map_err(|_| Error::Unproved)
}

pub(super) fn sync_parents(root: &StdFile, parents: &[StdFile]) -> Result<(), Error> {
    for parent in parents.iter().rev() {
        sync(parent)?;
    }
    sync(root)
}

pub(super) async fn disk<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|_| Error::Unproved)?
}
