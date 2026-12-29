//! Linux `sock_diag` facts about one connected `AF_UNIX` stream socket.
//!
//! The socket's PID credential names its opener. The diagnostic inode identifies its
//! actual remote endpoint, which can outlive or move away from that opener. The Linux
//! machine broker and the container host both pin a peer endpoint with this query.
//!
//! The kernel looks a Unix socket inode up only in the network namespace of the asking
//! netlink socket. A container's sockets therefore need `peer_inode_in`, which caches
//! one netlink socket per container network namespace.
//!
//! `peer_credentials` and `peer_pidfd` read what the kernel recorded about the peer
//! process when it connected.

mod netlink;

use netlink::{diag_socket, diag_socket_in, query_netns};
use std::{
    fs, io,
    mem::{size_of, zeroed},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd},
        unix::fs::MetadataExt,
    },
    path::Path,
};

/// Read `/proc/self/fdinfo/<fd>` for a held pidfd.
pub fn fdinfo_text(pidfd: BorrowedFd<'_>) -> io::Result<String> {
    fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd()))
}

/// Read the `pipe:[N]` target link of a descriptor owned by this process.
pub fn own_pipe_link(fd: BorrowedFd<'_>) -> io::Result<Option<String>> {
    let link = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("descriptor link is not UTF-8"))?;
    Ok(link.starts_with("pipe:[").then_some(link))
}

/// Open `provider`'s network namespace when `shim`, `provider`, and `expected` all match.
pub fn open_peer_net_ns(
    proc: &Path,
    (shim, provider): (i32, i32),
    expected: &str,
) -> io::Result<Option<OwnedFd>> {
    let shim_net = fs::read_link(proc.join(shim.to_string()).join("ns/net"))?;
    let net = OwnedFd::from(fs::File::open(
        proc.join(provider.to_string()).join("ns/net"),
    )?);
    let opened = fs::read_link(format!("/proc/self/fd/{}", net.as_raw_fd()))?;
    Ok((shim_net.as_os_str() == expected && opened == shim_net).then_some(net))
}

/// The inode of a socket that this process holds, from its `socket:[N]` link.
pub fn socket_inode(fd: BorrowedFd<'_>) -> io::Result<u32> {
    let name = fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd()))?;
    name.as_os_str()
        .as_encoded_bytes()
        .strip_prefix(b"socket:[")
        .and_then(|bytes| bytes.strip_suffix(b"]"))
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|bytes| bytes.parse::<u32>().ok())
        .filter(|inode| *inode != 0)
        .ok_or_else(unavailable)
}

pub(super) fn unavailable() -> io::Error {
    io::Error::other("Unix socket peer endpoint unavailable")
}

/// The inode of the connected peer endpoint of the local `AF_UNIX` stream socket
/// `local`. A socket of another type, or one whose peer closed, refuses.
pub fn peer_inode(local: u32) -> io::Result<u32> {
    query_netns(own_netns_id()?, local, diag_socket)
}

/// `peer_inode` for a socket of the network namespace `net` (an open `ns/net` file).
/// One `NETLINK_SOCK_DIAG` socket is cached per network namespace `(dev, ino)` so
/// repeated rechecks reuse it without spawning OS threads or calling `setns`.
/// Entering another namespace needs `CAP_SYS_ADMIN`.
pub fn peer_inode_in(net: BorrowedFd<'_>, local: u32) -> io::Result<u32> {
    let target = identity(net)?;
    query_netns(target, local, || {
        if target == own_netns_id()? {
            return diag_socket();
        }
        // A thread that cannot start (for example at the unit's task limit) is an error, not a panic.
        let socket = std::thread::scope(|scope| {
            let thread = std::thread::Builder::new().spawn_scoped(scope, || diag_socket_in(net))?;
            thread.join().map_err(|_| unavailable())
        });
        socket?
    })
}

fn own_netns_id() -> io::Result<(u64, u64)> {
    let meta = fs::metadata("/proc/thread-self/ns/net")?;
    Ok((meta.dev(), meta.ino()))
}

/// The device and inode of an open descriptor.
pub fn identity(fd: BorrowedFd<'_>) -> io::Result<(u64, u64)> {
    // SAFETY: zeroed `libc::stat` is initialized by `fstat` on success.
    let mut stat: libc::stat = unsafe { zeroed() };
    // SAFETY: `fd` is a valid open descriptor and `stat` is valid writable storage.
    if unsafe { libc::fstat(fd.as_raw_fd(), &mut stat) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((stat.st_dev, stat.st_ino))
}

/// The peer process of a connected socket, as the kernel recorded it at `connect`.
pub struct PeerCredentials {
    /// The PID in this process's PID namespace.
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// `SO_PEERCRED` of `socket`. A peer without a PID in this namespace refuses.
pub fn peer_credentials(socket: impl AsFd) -> io::Result<PeerCredentials> {
    // SAFETY: all-zero is a valid ucred.
    let mut cred: libc::ucred = unsafe { zeroed() };
    option(socket.as_fd(), libc::SO_PEERCRED, &mut cred)?;
    if cred.pid <= 0 {
        return Err(unavailable());
    }
    Ok(PeerCredentials {
        pid: cred.pid,
        uid: cred.uid,
        gid: cred.gid,
    })
}

/// A pidfd for the peer process of `socket`, taken by the kernel at `connect`
/// (`SO_PEERPIDFD`, Linux 6.5).
pub fn peer_pidfd(socket: impl AsFd) -> io::Result<OwnedFd> {
    let mut fd: libc::c_int = -1;
    option(socket.as_fd(), libc::SO_PEERPIDFD, &mut fd)?;
    if fd < 0 {
        return Err(unavailable());
    }
    // SAFETY: the kernel returned a new descriptor that this process owns.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn option<T>(socket: BorrowedFd<'_>, name: libc::c_int, value: &mut T) -> io::Result<()> {
    let mut len = size_of::<T>() as libc::socklen_t;
    // SAFETY: `value` is a valid buffer of `len` bytes for this socket option.
    let status = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            name,
            std::ptr::from_mut(value).cast(),
            &mut len,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    if len as usize != size_of::<T>() {
        return Err(unavailable());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::unix::net::{UnixDatagram, UnixStream},
        time::{Duration, Instant},
    };

    #[test]
    fn kernel_query_pins_the_connected_peer_and_refuses_a_datagram_socket() {
        let (host, provider) = UnixStream::pair().unwrap();
        let (local, remote) = (
            socket_inode(host.as_fd()).unwrap(),
            socket_inode(provider.as_fd()).unwrap(),
        );
        assert_eq!(peer_inode(local).unwrap(), remote);
        let first_fd = netlink::cached_fd_for(own_netns_id().unwrap()).unwrap();
        assert_eq!(peer_inode(remote).unwrap(), local);
        assert_eq!(
            netlink::cached_fd_for(own_netns_id().unwrap()),
            Some(first_fd),
            "repeated queries in the same netns reuse the cached netlink socket"
        );
        let own_ns = fs::File::open("/proc/self/ns/net").unwrap();
        assert_eq!(peer_inode_in(own_ns.as_fd(), local).unwrap(), remote);
        assert_eq!(
            netlink::cached_fd_for(own_netns_id().unwrap()),
            Some(first_fd),
            "peer_inode_in reuses the cached netlink socket for the same netns"
        );
        drop(provider);
        let deadline = Instant::now() + Duration::from_secs(5);
        while peer_inode(local).is_ok() {
            assert!(Instant::now() < deadline, "the peer is still there");
            std::thread::sleep(Duration::from_millis(1));
        }
        let (datagram, _other) = UnixDatagram::pair().unwrap();
        assert!(peer_inode(socket_inode(datagram.as_fd()).unwrap()).is_err());
    }

    #[test]
    fn peer_credentials_and_pidfd_name_the_connecting_process() {
        let (host, _provider) = UnixStream::pair().unwrap();
        let cred = peer_credentials(&host).unwrap();
        // SAFETY: getuid and getgid have no preconditions.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let pid = std::process::id().cast_signed();
        assert_eq!((cred.pid, cred.uid, cred.gid), (pid, uid, gid));
        let pidfd = peer_pidfd(&host).unwrap();
        let fdinfo = fs::read_to_string(format!("/proc/self/fdinfo/{}", pidfd.as_raw_fd()));
        let pid_line = format!("Pid:\t{}", std::process::id());
        assert!(fdinfo.unwrap().lines().any(|line| line == pid_line));
        let meta = fs::metadata("/proc/self/ns/net").unwrap();
        let net = fs::File::open("/proc/self/ns/net").unwrap();
        assert_eq!(identity(net.as_fd()).unwrap(), (meta.dev(), meta.ino()));
    }

    fn pair_in_new_namespace() -> ((UnixStream, UnixStream), OwnedFd) {
        // SAFETY: only this short-lived thread leaves the test's network namespace.
        assert_eq!(unsafe { libc::unshare(libc::CLONE_NEWNET) }, 0);
        let net = fs::File::open("/proc/thread-self/ns/net").unwrap();
        (UnixStream::pair().unwrap(), OwnedFd::from(net))
    }

    /// A socket pair made in a new network namespace: the plain query from this
    /// namespace finds no such inode, and the namespace-entering query pins the peer.
    #[test]
    #[ignore = "needs CAP_SYS_ADMIN for unshare(CLONE_NEWNET) and setns; run as root"]
    fn a_socket_of_another_network_namespace_needs_the_namespace_query() {
        let (pair, net) = std::thread::spawn(pair_in_new_namespace).join().unwrap();
        let local = socket_inode(pair.0.as_fd()).unwrap();
        let remote = socket_inode(pair.1.as_fd()).unwrap();
        assert!(peer_inode(local).is_err());
        assert_eq!(peer_inode_in(net.as_fd(), local).unwrap(), remote);
        let own = fs::File::open("/proc/self/ns/net").unwrap();
        let (here, _there) = UnixStream::pair().unwrap();
        let here_inode = socket_inode(here.as_fd()).unwrap();
        assert!(peer_inode_in(own.as_fd(), here_inode).is_ok());
        assert!(peer_inode_in(own.as_fd(), local).is_err());
    }
}
