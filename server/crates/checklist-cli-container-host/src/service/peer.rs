//! Kernel facts about one connection and the pinned shim file.
use crate::admission::{Admission, Link};
use crate::config::Config;
use crate::container::LiveContainer;
use crate::procfs::fdinfo_pid;
use crate::stdio::{Kind, Stdio};
use crate::{Refusal, unavailable};
use checklist_cli_native_proof::socket_peer::{
    fdinfo_text, open_peer_net_ns, own_pipe_link, peer_inode_in, socket_inode,
};
pub(super) use checklist_cli_native_proof::socket_peer::{
    identity, peer_credentials as credentials, peer_pidfd as pidfd,
};
use std::io;
use std::os::{
    fd::{AsFd, BorrowedFd, OwnedFd},
    unix::fs::MetadataExt,
};
use std::path::Path;

pub(super) fn pidfd_pid(pidfd: &OwnedFd) -> Result<i32, Refusal> {
    fdinfo_pid(&fdinfo_text(pidfd.as_fd())?).ok_or(Refusal::UnknownProcess)
}
pub(super) enum End {
    Pipe(String),
    Socket { local: u32, peer: u32 },
}
impl End {
    pub(super) fn of(stdio: &Stdio, net: BorrowedFd<'_>) -> Result<Self, Refusal> {
        if stdio.kind == Kind::Pipe {
            return own_pipe_link(stdio.fd.as_fd())?
                .map(Self::Pipe)
                .ok_or(Refusal::ExtraHolder);
        }
        let local = socket_inode(stdio.fd.as_fd()).map_err(|_| Refusal::ExtraHolder)?;
        Ok(Self::Socket {
            local,
            peer: query(net, local)?,
        })
    }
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
fn query(net: BorrowedFd<'_>, local: u32) -> Result<u32, Refusal> {
    peer_inode_in(net, local)
        .map_err(|e| unavailable(format_args!("sock_diag peer query failed: {e}")))
}
pub(super) fn network(
    proc: &Path,
    pids: (i32, i32),
    container: &LiveContainer,
) -> Result<OwnedFd, Refusal> {
    open_peer_net_ns(proc, pids, &container.net_namespace)?.ok_or(Refusal::WrongContainer)
}
pub(super) fn pinned_shims(config: &Config) -> io::Result<Vec<(u64, u64)>> {
    let mut shims = Vec::new();
    for (index, (path, sha256)) in config.shims().enumerate() {
        match pinned_shim(path, sha256) {
            Ok(id) => shims.push(id),
            Err(e) if index > 0 && e.kind() == io::ErrorKind::NotFound => {
                eprintln!(
                    "checklist-container-host: no previous shim file; only the current shim admits"
                );
            }
            Err(e) => return Err(e),
        }
    }
    Ok(shims)
}
pub(super) fn pinned_shim(path: &Path, sha256: &str) -> io::Result<(u64, u64)> {
    let mut file = std::fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || meta.mode() & 0o022 != 0 {
        return Err(io::Error::other(
            "the shim file is not root-owned and read-only",
        ));
    }
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0_u8; 32 * 1024];
    loop {
        let count = io::Read::read(&mut file, &mut buf)?;
        if count == 0 {
            break;
        }
        hasher.update(&buf[..count]);
    }
    let hex: String = hasher
        .finish()
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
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
