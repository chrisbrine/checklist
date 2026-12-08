//! Kernel facts about one connection and the pinned shim file.

use crate::{
    Refusal,
    admission::{Admission, Link},
    config::Config,
    container::LiveContainer,
    procfs::fdinfo_pid,
    stdio::{Kind, Stdio},
};
use checklist_cli_native_proof::socket_peer::{peer_inode_in, socket_inode};
use std::{
    io,
    mem::{size_of, zeroed},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::{fs::MetadataExt, net::UnixStream},
    },
    path::Path,
};

/// `SO_PEERPIDFD` (Linux 6.5).
const SO_PEERPIDFD: libc::c_int = 77;

/// The peer's PID, UID and GID in the host namespaces.
pub(super) struct Credentials {
    pub(super) pid: i32,
    pub(super) uid: u32,
    pub(super) gid: u32,
}

pub(super) fn credentials(stream: &UnixStream) -> Result<Credentials, Refusal> {
    // SAFETY: all-zero is a valid ucred.
    let mut cred: libc::ucred = unsafe { zeroed() };
    option(stream, libc::SO_PEERCRED, &mut cred)?;
    if cred.pid <= 0 {
        return Err(Refusal::Unavailable);
    }
    Ok(Credentials {
        pid: cred.pid,
        uid: cred.uid,
        gid: cred.gid,
    })
}

/// A pidfd for the peer process, taken by the kernel at `connect`.
pub(super) fn pidfd(stream: &UnixStream) -> Result<OwnedFd, Refusal> {
    let mut fd: libc::c_int = -1;
    option(stream, SO_PEERPIDFD, &mut fd)?;
    if fd < 0 {
        return Err(Refusal::Unavailable);
    }
    // SAFETY: the kernel returned a new descriptor that this process owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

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
    peer_inode_in(net, local).map_err(|error| {
        eprintln!("checklist-container-host: sock_diag peer query failed: {error}");
        Refusal::Unavailable
    })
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
        .map_err(|_| Refusal::Unavailable)?;
    if link.starts_with("pipe:[") {
        Ok(link)
    } else {
        Err(Refusal::ExtraHolder)
    }
}

/// Device and inode of an open descriptor.
pub(super) fn identity(fd: RawFd) -> io::Result<(u64, u64)> {
    // SAFETY: all-zero is a valid stat buffer for fstat to fill.
    let mut stat: libc::stat = unsafe { zeroed() };
    // SAFETY: `fd` is open for the call and `stat` is a valid buffer.
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((stat.st_dev, stat.st_ino))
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

fn option<T>(stream: &UnixStream, name: libc::c_int, value: &mut T) -> Result<(), Refusal> {
    let mut len = size_of::<T>() as libc::socklen_t;
    // SAFETY: `value` is a valid buffer of `len` bytes for this socket option.
    let status = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            name,
            std::ptr::from_mut(value).cast(),
            &mut len,
        )
    };
    if status != 0 || len as usize != size_of::<T>() {
        return Err(Refusal::Unavailable);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{admission::ProviderKind, procfs::Process};
    use std::{os::unix::net::UnixStream, process::Command};

    fn holder(peer: &UnixStream) -> std::process::Child {
        let stdin = peer.try_clone().unwrap();
        Command::new("sleep")
            .arg("30")
            .stdin(OwnedFd::from(stdin))
            .spawn()
            .unwrap()
    }

    /// A config whose current shim is the root-owned `/usr/bin/env` and whose previous
    /// shim is `previous`.
    fn shims(previous: &Path, sha256: &str) -> io::Result<Vec<(u64, u64)>> {
        let current = std::fs::read("/usr/bin/env").unwrap();
        let hex = |bytes: &[u8]| {
            let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
            digest
                .as_ref()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        };
        let config: Config = serde_json::from_value(serde_json::json!({
            "socket": "/run/test.sock", "shim_path": "/usr/bin/env", "shim_sha256": hex(&current),
            "previous_shim": {"path": previous, "sha256": sha256},
            "uid": 1000, "gid": 1000, "providers": [], "issuers": []
        }))
        .unwrap();
        pinned_shims(&config)
    }

    #[test]
    fn the_previous_shim_is_pinned_with_the_same_checks() {
        let missing = Path::new("/nonexistent/checklist.previous");
        assert_eq!(shims(missing, &"a".repeat(64)).unwrap().len(), 1);
        let true_bytes = std::fs::read("/usr/bin/true").unwrap();
        let digest = ring::digest::digest(&ring::digest::SHA256, &true_bytes);
        let hex: String = digest.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        let both = shims(Path::new("/usr/bin/true"), &hex).unwrap();
        assert_eq!(both.len(), 2);
        assert_ne!(both[0], both[1]);
        assert!(shims(Path::new("/usr/bin/true"), &"a".repeat(64)).is_err());
        let own = std::env::temp_dir().join(format!("cl-previous-{}", std::process::id()));
        std::fs::write(&own, &true_bytes).unwrap();
        let refused = shims(&own, &hex);
        std::fs::remove_file(&own).unwrap();
        assert!(
            refused.is_err(),
            "a file that the test user owns was pinned"
        );
    }

    /// The test process is the shim and the host; a child process is the provider.
    #[test]
    fn a_socket_end_admits_only_a_peer_held_by_the_provider_alone() {
        let proc = Path::new("/proc");
        let (local, peer) = UnixStream::pair().unwrap();
        let (mut provider, mut extra) = (holder(&peer), holder(&peer));
        let fd = OwnedFd::from(local);
        // The shim keeps its socket open while the host checks it.
        let shim = Stdio {
            fd,
            kind: Kind::Socket,
        };
        let net = std::fs::File::open("/proc/self/ns/net").unwrap();
        let net = net.as_fd();
        let end = End::of(&shim, net).unwrap();
        let container = LiveContainer {
            name: "test".into(),
            id: String::new(),
            pid_namespace: String::new(),
            mount_namespace: String::new(),
            net_namespace: String::new(),
        };
        let pid = |child: &std::process::Child| child.id().cast_signed();
        let me = std::process::id().cast_signed();
        let stat = |pid| (pid, Process::new(proc, pid).stat().unwrap());
        let admission = Admission {
            container: &container,
            provider: ProviderKind::Claude,
            shim: stat(me),
            parent: stat(pid(&provider)),
        };
        drop(peer);
        // The scope stands in for the container's cgroup tree plus the host.
        let ends = [end];
        let scoped = |pids: &[i32]| verify_ends(&ends, &admission, (proc, pids), me, net);
        let outside = scoped(&[me, pid(&provider)]);
        let refused = scoped(&[me, pid(&provider), pid(&extra)]);
        extra.kill().unwrap();
        extra.wait().unwrap();
        let admitted = scoped(&[me, pid(&provider), pid(&extra)]);
        provider.kill().unwrap();
        provider.wait().unwrap();
        assert_eq!(outside, Ok(()), "a holder outside the scope is not read");
        assert_eq!(refused, Err(Refusal::ExtraHolder));
        assert_eq!(admitted, Ok(()));
        assert!(scoped(&[me, pid(&provider)]).is_err());
    }
}
