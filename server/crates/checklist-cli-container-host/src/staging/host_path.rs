//! The host path of a container workspace, for the source capture.
//!
//! Host Git needs `getcwd`, which fails for a directory reached through
//! `/proc/<pid>/root`: that mount is in the container's mount namespace. So the capture
//! uses the workspace's host path. Root finds it from the container's bind mounts
//! (`docker inspect` at each capture, so a recreated container is followed), opens it
//! with `openat2` and no symlink, and requires the admitted (device, inode) from both the
//! host path and the container path. The path never comes from container text alone.

use super::{
    mount_path::{Mount, choose},
    refused,
};
use crate::contained::open_at;
use checklist_cli_container_relay::docker::docker_inspect;
use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::MetadataExt,
    },
};

/// The host path of `workspace` (a container path) in the container `name`. `contained`
/// is that directory opened through the container root.
pub(super) fn resolve(
    name: &str,
    workspace: &str,
    contained: &OwnedFd,
    identity: (u64, u64),
) -> io::Result<(String, File)> {
    let output =
        docker_inspect("{{json .Mounts}}", &[name]).map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
    let mounts: Vec<Mount> = serde_json::from_slice(&output).map_err(|_| mismatch())?;
    locate(&mounts, workspace, contained, identity)
}

/// The host path of `workspace` under `mounts`, checked against `identity`.
pub(super) fn locate(
    mounts: &[Mount],
    workspace: &str,
    contained: &OwnedFd,
    identity: (u64, u64),
) -> io::Result<(String, File)> {
    let (source, rest) = choose(mounts, workspace).ok_or_else(mismatch)?;
    let resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    let flags = libc::O_PATH | libc::O_DIRECTORY;
    let root = File::open("/")?;
    let mut host = open_at(root.as_fd(), &source[1..], flags, resolve).map_err(|_| mismatch())?;
    if !rest.is_empty() {
        let beneath = resolve | libc::RESOLVE_BENEATH | libc::RESOLVE_NO_XDEV;
        host = open_at(host.as_fd(), rest, flags, beneath).map_err(|_| mismatch())?;
    }
    if pin(&host)? != identity || pin(contained)? != identity {
        return Err(mismatch());
    }
    let path = if rest.is_empty() {
        source.to_owned()
    } else {
        format!("{}/{rest}", source.trim_end_matches('/'))
    };
    Ok((path, host.into()))
}

fn pin(directory: &OwnedFd) -> io::Result<(u64, u64)> {
    let seen = File::from(directory.try_clone()?).metadata()?;
    Ok((seen.dev(), seen.ino()))
}

fn mismatch() -> io::Error {
    refused("ROOT_MISMATCH")
}

#[cfg(test)]
mod tests;
