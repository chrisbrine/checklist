//! Host path resolution for container workspaces, with short-TTL mount caching.
use super::mount_path::{Mount, MountsCache, choose};
use super::refused;
use crate::contained::open_at;
use checklist_cli_container_relay::docker::docker_inspect;
use std::fs::File;
use std::io;
use std::os::{
    fd::{AsFd, OwnedFd},
    unix::fs::MetadataExt,
};
use std::time::Duration;

const MOUNTS_CACHE_TTL: Duration = Duration::from_secs(10);
static MOUNTS_CACHE: MountsCache = MountsCache::new();

pub(super) fn resolve(
    name: &str,
    process: &crate::procfs::Process,
    workspace: &str,
    contained: &OwnedFd,
    identity: (u64, u64),
) -> io::Result<(String, File)> {
    let ns = process
        .namespace("mnt")
        .map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
    let fetch = || {
        let out = docker_inspect("{{json .Mounts}}", &[name])
            .map_err(|_| refused("FILE_ACCESS_REQUIRED"))?;
        serde_json::from_slice(&out).map_err(|_| refused("ROOT_MISMATCH"))
    };
    MOUNTS_CACHE.resolve(MOUNTS_CACHE_TTL, name, &ns, fetch, |m| {
        locate(m, workspace, contained, identity)
    })
}
pub(super) fn locate(
    mounts: &[Mount],
    workspace: &str,
    contained: &OwnedFd,
    identity: (u64, u64),
) -> io::Result<(String, File)> {
    let (source, rest) = choose(mounts, workspace).ok_or_else(|| refused("ROOT_MISMATCH"))?;
    let resolve = libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_MAGICLINKS;
    let flags = libc::O_PATH | libc::O_DIRECTORY;
    let root = File::open("/")?;
    let mut host = open_at(root.as_fd(), &source[1..], flags, resolve)
        .map_err(|_| refused("ROOT_MISMATCH"))?;
    if !rest.is_empty() {
        let beneath = resolve | libc::RESOLVE_BENEATH | libc::RESOLVE_NO_XDEV;
        host = open_at(host.as_fd(), rest, flags, beneath).map_err(|_| refused("ROOT_MISMATCH"))?;
    }
    if pin(&host)? != identity || pin(contained)? != identity {
        return Err(refused("ROOT_MISMATCH"));
    }
    let path = if rest.is_empty() {
        source.to_owned()
    } else {
        format!("{}/{rest}", source.trim_end_matches('/'))
    };
    Ok((path, host.into()))
}
fn pin(fd: &OwnedFd) -> io::Result<(u64, u64)> {
    let m = File::from(fd.try_clone()?).metadata()?;
    Ok((m.dev(), m.ino()))
}
#[cfg(test)]
mod tests;
