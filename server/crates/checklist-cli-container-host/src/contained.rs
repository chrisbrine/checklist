//! Open a container path for root without leaving the container root.

pub use checklist_cli_capture::file_scopes::{descriptor_path, open_at};
use std::{
    fs::File,
    io,
    os::fd::{AsFd, OwnedFd},
    path::Path,
};

/// Open the directory `path` (a container path) inside the root of the process at `root`
/// (`/proc/<pid>/root`). The kernel refuses any symlink or magic link on the way.
pub fn open_dir(root: &Path, path: &str) -> io::Result<OwnedFd> {
    open_in_root(root, path, libc::O_RDONLY | libc::O_DIRECTORY)
}

fn open_in_root(root: &Path, path: &str, flags: i32) -> io::Result<OwnedFd> {
    let base = File::open(root)?;
    let resolve = libc::RESOLVE_IN_ROOT | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    open_at(base.as_fd(), path.trim_start_matches('/'), flags, resolve)
}

/// Pin and inspect a file before opening it for reading. This avoids opening devices and FIFOs.
pub(crate) fn open_regular(root: &Path, path: &str) -> io::Result<File> {
    let pin = File::from(open_in_root(root, path, libc::O_PATH)?);
    if !pin.metadata()?.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    File::open(descriptor_path(&pin))
}
