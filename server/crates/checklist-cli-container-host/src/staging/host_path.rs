//! The host path of a container workspace, for the source capture.
//!
//! Host Git needs `getcwd`, which fails for a directory reached through
//! `/proc/<pid>/root`: that mount is in the container's mount namespace. So the capture
//! uses the workspace's host path. Root finds it from the container's bind mounts
//! (`docker inspect` at each capture, so a recreated container is followed), opens it
//! with `openat2` and no symlink, and requires the admitted (device, inode) from both the
//! host path and the container path. The path never comes from container text alone.

use super::refused;
use crate::{contained::open_at, container::docker_inspect};
use serde::Deserialize;
use std::{
    fs::File,
    io,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::MetadataExt,
    },
};

/// One entry of `docker inspect` `.Mounts`.
#[derive(Deserialize)]
pub(super) struct Mount {
    #[serde(rename = "Type")]
    kind: String,
    #[serde(rename = "Source")]
    source: String,
    #[serde(rename = "Destination")]
    destination: String,
}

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
    let (source, rest) = choose(mounts, workspace)?;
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

/// The bind mount whose destination is the longest component prefix of `workspace`, and
/// the rest of the path beneath it. A longer mount of another type shadows a bind, so
/// it refuses rather than falls back.
fn choose<'a>(mounts: &'a [Mount], workspace: &'a str) -> io::Result<(&'a str, &'a str)> {
    if !canonical(workspace) {
        return Err(mismatch());
    }
    let beneath = |mount: &'a Mount| {
        let destination = mount.destination.trim_end_matches('/');
        let rest = workspace.strip_prefix(destination)?;
        (rest.is_empty() || rest.starts_with('/')).then(|| (mount, rest.trim_start_matches('/')))
    };
    let (mount, rest) = mounts
        .iter()
        .filter(|mount| canonical(&mount.destination))
        .filter_map(beneath)
        .max_by_key(|(mount, _)| mount.destination.len())
        .ok_or_else(mismatch)?;
    if mount.kind != "bind" || !canonical(&mount.source) || mount.source == "/" {
        return Err(mismatch());
    }
    Ok((&mount.source, rest))
}

/// An absolute path with no empty, `.` or `..` part and no trailing slash, or `/`.
fn canonical(path: &str) -> bool {
    path == "/"
        || path.strip_prefix('/').is_some_and(|rest| {
            !rest.contains('\0') && rest.split('/').all(|part| !matches!(part, "" | "." | ".."))
        })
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
