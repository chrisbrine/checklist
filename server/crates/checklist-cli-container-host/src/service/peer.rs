//! Kernel facts about one connection and the pinned shim file.

use crate::{
    Refusal,
    admission::{Admission, Link},
    config::Config,
    container::LiveContainer,
    procfs::fdinfo_pid,
    stdio::{Kind, Stdio},
    unavailable,
};
pub(super) use checklist_cli_native_proof::socket_peer::{
    identity, peer_credentials as credentials, peer_pidfd as pidfd,
};
use checklist_cli_native_proof::socket_peer::{peer_inode_in, socket_inode};
use std::{
    io,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::Path,
};

/// The PID that `pidfd` pins. An ended process refuses.
pub(super) fn pidfd_pid(pidfd: &OwnedFd) -> Result<i32, Refusal> {
    let text = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd()))?;
    fdinfo_pid(&text).ok_or(Refusal::UnknownProcess)
}

/// The kernel object behind one received stdio descriptor.
pub(super) enum End {
    /// `pipe:[N]`: the provider holds the other end of the same pipe.
    Pipe(String),
    /// The shim's socket and its connected peer endpoint, which the provider holds.
    Socket { local: u32, peer: u32 },
}

impl End {
    pub(super) fn of(stdio: &Stdio, net: BorrowedFd<'_>) -> Result<Self, Refusal> {
        if stdio.kind == Kind::Pipe {
            return own_link(&stdio.fd).map(Self::Pipe);
        }
        let local = socket_inode(stdio.fd.as_fd()).map_err(|_| Refusal::ExtraHolder)?;
        let peer = query(net, local)?;
        Ok(Self::Socket { local, peer })
    }

    /// The holder link text of this end.
    fn link(&self) -> Link {
        match self {
            Self::Pipe(link) => Link::Pipe(link.clone()),
            Self::Socket { local, peer } => Link::Socket {
                local: format!("socket:[{local}]"),
                peer: format!("socket:[{peer}]"),
            },
        }
    }
}

/// Only the admitted processes of `scope` hold the objects of all `ends`, checked in one
/// holder pass; each socket end keeps the same connected peer.
pub(super) fn verify_ends(
    ends: &[End],
    admission: &Admission<'_>,
    (proc, scope): (&Path, &[i32]),
    host: i32,
    net: BorrowedFd<'_>,
) -> Result<(), Refusal> {
    let links: Vec<Link> = ends.iter().map(End::link).collect();
    admission.verify_links(proc, scope, &links, host)?;
    for end in ends {
        if let End::Socket { local, peer } = end
            && query(net, *local)? != *peer
        {
            return Err(Refusal::ExtraHolder);
        }
    }
    Ok(())
}

/// The peer endpoint of the socket `local`, asked in the container's network namespace.
/// A failed kernel query is an operating error: it refuses as unavailable and is logged.
fn query(net: BorrowedFd<'_>, local: u32) -> Result<u32, Refusal> {
    peer_inode_in(net, local)
        .map_err(|error| unavailable(format_args!("sock_diag peer query failed: {error}")))
}

/// The container's network namespace, opened from the provider. The shim, the provider
/// and the container's init must share it: the kernel finds the shim's Unix sockets only
/// from a `sock_diag` socket of that namespace.
pub(super) fn network(
    proc: &Path,
    (shim, provider): (i32, i32),
    container: &LiveContainer,
) -> Result<OwnedFd, Refusal> {
    let shim_net = std::fs::read_link(proc.join(shim.to_string()).join("ns/net"))?;
    let net = OwnedFd::from(std::fs::File::open(
        proc.join(provider.to_string()).join("ns/net"),
    )?);
    let opened = std::fs::read_link(format!("/proc/self/fd/{}", net.as_raw_fd()))?;
    if shim_net.as_os_str() != container.net_namespace.as_str() || opened != shim_net {
        return Err(Refusal::WrongContainer);
    }
    Ok(net)
}

/// The link text of one of this process's descriptors, for example `pipe:[9]`.
fn own_link(fd: &OwnedFd) -> Result<String, Refusal> {
    let link = std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
    let link = link
        .into_os_string()
        .into_string()
        .map_err(|_| unavailable("the link of a stdio descriptor is not UTF-8"))?;
    if link.starts_with("pipe:[") {
        Ok(link)
    } else {
        Err(Refusal::ExtraHolder)
    }
}

/// Pin the current shim file and the previous one from `config`. The previous entry
/// keeps the shims of the last release through a restart. A missing previous file is
/// not an error (nothing runs it); any other fault of either file stops the start.
pub(super) fn pinned_shims(config: &Config) -> io::Result<Vec<(u64, u64)>> {
    let mut shims = Vec::new();
    for (index, (path, sha256)) in config.shims().enumerate() {
        match pinned_shim(path, sha256) {
            Ok(identity) => shims.push(identity),
            Err(error) if index > 0 && error.kind() == io::ErrorKind::NotFound => {
                eprintln!(
                    "checklist-container-host: no previous shim file; only the current shim admits"
                );
            }
            Err(error) => return Err(error),
        }
    }
    Ok(shims)
}

/// The shim must be a root-owned regular file that no group or other user can write,
/// with the pinned SHA-256. Returns its device and inode.
pub(super) fn pinned_shim(path: &Path, sha256: &str) -> io::Result<(u64, u64)> {
    let mut file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "the shim file is not root-owned and read-only",
        ));
    }
    let mut bytes = Vec::new();
    io::Read::read_to_end(&mut file, &mut bytes)?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    let hex: String = digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    if hex != sha256 {
        return Err(io::Error::other(
            "the shim file does not match its pinned hash",
        ));
    }
    Ok((meta.dev(), meta.ino()))
}

#[cfg(test)]
#[path = "peer_tests.rs"]
mod tests;
