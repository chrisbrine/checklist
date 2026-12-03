//! Descriptor-relative, read-only access to the private staging directory.

use std::{
    ffi::{CString, c_char, c_int},
    fs::File,
    io,
    os::fd::{AsRawFd, FromRawFd},
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

#[cfg(target_os = "macos")]
const FLAGS: c_int = 0x0100_0000 | 0x0100 | 0x0004; // CLOEXEC | NOFOLLOW | NONBLOCK
#[cfg(target_os = "linux")]
const FLAGS: c_int = 0o2000000 | 0o400000 | 0o4000; // CLOEXEC | NOFOLLOW | NONBLOCK
#[cfg(target_os = "macos")]
const DIRECTORY: c_int = 0x0010_0000;
#[cfg(target_os = "linux")]
const DIRECTORY: c_int = 0o200000;

unsafe extern "C" {
    fn openat(dir: c_int, name: *const c_char, flags: c_int, ...) -> c_int;
}

fn open(parent: &File, name: &[u8], directory: bool) -> io::Result<File> {
    let name = CString::new(name)?;
    let flags = FLAGS | if directory { DIRECTORY } else { 0 };
    // SAFETY: parent and the NUL-terminated name remain borrowed for this
    // call. Read-only flags do not require a mode argument.
    let fd = unsafe { openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful openat returns a new descriptor that we own.
    let file = unsafe { File::from_raw_fd(fd) };
    if !directory && !file.metadata()?.file_type().is_file() {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(file)
}

pub(super) struct Root(File);

impl Root {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let mut directory = File::open(if path.is_absolute() { "/" } else { "." })?;
        for component in path.components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => directory = open(&directory, name.as_bytes(), true)?,
                _ => return Err(io::ErrorKind::InvalidInput.into()),
            }
        }
        Ok(Self(directory))
    }

    pub(super) fn file(&self, path: &str) -> io::Result<File> {
        if let Some((directory, name)) = path.split_once('/') {
            let directory = open(&self.0, directory.as_bytes(), true)?;
            return open(&directory, name.as_bytes(), false);
        }
        open(&self.0, path.as_bytes(), false)
    }
}

/// ExactStorage takes a path. Reopen the pinned file, never the supplied name.
pub(super) fn descriptor_path(file: &File) -> PathBuf {
    #[cfg(target_os = "linux")]
    let directory = "/proc/self/fd";
    #[cfg(target_os = "macos")]
    let directory = "/dev/fd";
    Path::new(directory).join(file.as_raw_fd().to_string())
}
