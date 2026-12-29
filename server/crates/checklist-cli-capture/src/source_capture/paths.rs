//! Platform-generic pinned workspace path access and file observation.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

pub(super) use checklist_client::transport::file_observation::{
    EntryKind, FileObservation as Observation,
};
#[cfg(unix)]
pub(super) use unix::{Leaf, is_not_dir_error, open_root};
#[cfg(target_os = "linux")]
pub(super) use unix::{open_git_root, trusted_node};
#[cfg(windows)]
pub(super) use windows::{Leaf, is_not_dir_error, open_git_root, open_root};

use std::{
    fs::File,
    io::{self, Read, Write},
};

pub(super) fn refused(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub(super) fn relative(path: &str) -> io::Result<()> {
    if !checklist_client::transport::valid_source_path(path) {
        return Err(refused("SOURCE_PATH_OUTSIDE_SCOPE"));
    }
    Ok(())
}

pub(super) fn copy_file(
    root: &File,
    path: &str,
    destination: &mut File,
    limit: u64,
    live: impl Fn() -> io::Result<()>,
) -> io::Result<(u64, String)> {
    use ring::digest;
    let leaf = Leaf::at(root, path)?;
    let expected = leaf.stat()?;
    if expected.kind() != EntryKind::File || expected.links != 1 {
        return Err(refused("FILE_ACCESS_REQUIRED"));
    }
    if expected.size > limit {
        return Err(refused("FILE_TOO_LARGE"));
    }
    let mut source = leaf.open_file(&expected)?;
    let mut hash = digest::Context::new(&digest::SHA256);
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut size = 0;
    loop {
        live()?;
        let read = source.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        size += read as u64;
        if size > expected.size {
            return Err(refused("SOURCE_CHANGED"));
        }
        hash.update(&buffer[..read]);
        destination.write_all(&buffer[..read])?;
    }
    if size != expected.size
        || leaf.stat()? != expected
        || Observation::from_file(&source)? != expected
    {
        return Err(refused("SOURCE_CHANGED"));
    }
    let checksum = checklist_client::transport::encode_hex(hash.finish().as_ref());
    Ok((size, checksum))
}
