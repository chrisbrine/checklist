//! Linux `sock_diag` facts about one connected `AF_UNIX` stream socket.
//!
//! The socket's PID credential names its opener. The diagnostic inode identifies its
//! actual remote endpoint, which can outlive or move away from that opener. The Linux
//! machine broker and the container host both pin a peer endpoint with this query.
//!
//! The kernel looks a Unix socket inode up only in the network namespace of the asking
//! netlink socket. A container's sockets therefore need `peer_inode_in`, which makes the
//! netlink socket inside the container's network namespace.
//!
//! `peer_credentials` and `peer_pidfd` read what the kernel recorded about the peer
//! process when it connected.

use std::{
    fs, io,
    mem::{size_of, size_of_val, zeroed},
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::fs::MetadataExt,
    },
};

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const SHOW_PEER: u32 = 4;
const PEER_ATTRIBUTE: u16 = 2;
const HEADER_SIZE: usize = 16;
const MESSAGE_SIZE: usize = 16;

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

fn unavailable() -> io::Error {
    io::Error::other("Unix socket peer endpoint unavailable")
}

/// The inode of the connected peer endpoint of the local `AF_UNIX` stream socket
/// `local`. A socket of another type, or one whose peer closed, refuses.
pub fn peer_inode(local: u32) -> io::Result<u32> {
    query(&diag_socket()?, local)
}

/// `peer_inode` for a socket of the network namespace `net` (an open `ns/net` file).
/// For another namespace, a short-lived thread enters `net` and makes the netlink socket
/// there; the socket keeps that namespace. The calling thread never changes namespace.
/// Entering another namespace needs `CAP_SYS_ADMIN`.
pub fn peer_inode_in(net: BorrowedFd<'_>, local: u32) -> io::Result<u32> {
    let own = fs::File::open("/proc/thread-self/ns/net")?;
    if identity(own.as_fd())? == identity(net)? {
        return peer_inode(local);
    }
    // A thread that cannot start (for example at the unit's task limit) is an error, not a panic.
    let socket = std::thread::scope(|scope| {
        let thread = std::thread::Builder::new().spawn_scoped(scope, || diag_socket_in(net))?;
        thread.join().map_err(|_| unavailable())
    });
    query(&socket??, local)
}

/// Run on a short-lived thread only: enter `net`, then make the netlink socket there.
fn diag_socket_in(net: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    // SAFETY: `net` is an open namespace file; only the calling thread changes namespace.
    if unsafe { libc::setns(net.as_raw_fd(), libc::CLONE_NEWNET) } != 0 {
        return Err(io::Error::last_os_error());
    }
    diag_socket()
}

/// The device and inode of an open descriptor.
pub fn identity(fd: BorrowedFd<'_>) -> io::Result<(u64, u64)> {
    let meta = fs::File::from(fd.try_clone_to_owned()?).metadata()?;
    Ok((meta.dev(), meta.ino()))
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

fn query(socket: &OwnedFd, local: u32) -> io::Result<u32> {
    let request = diag_request(local);
    // SAFETY: the connected kernel socket and request buffer are valid.
    let wrote = unsafe {
        libc::send(
            socket.as_raw_fd(),
            request.as_ptr().cast(),
            request.len(),
            0,
        )
    };
    if wrote != request.len() as isize {
        return Err(unavailable());
    }
    let mut reply = [0_u8; 128];
    let len = recv_kernel(socket.as_raw_fd(), &mut reply)?;
    parse_peer(&reply[..len], local).ok_or_else(unavailable)
}

fn recv_kernel(raw: RawFd, reply: &mut [u8]) -> io::Result<usize> {
    // SAFETY: zero initializes the source address and recvfrom fills it in.
    let mut sender: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    let mut addr_len = size_of_val(&sender) as libc::socklen_t;
    // SAFETY: the descriptor and output buffers stay live for the call.
    let len = unsafe {
        libc::recvfrom(
            raw,
            reply.as_mut_ptr().cast(),
            reply.len(),
            libc::MSG_TRUNC,
            (&raw mut sender).cast(),
            &mut addr_len,
        )
    };
    if addr_len as usize != size_of_val(&sender)
        || sender.nl_family != libc::AF_NETLINK as libc::sa_family_t
        || sender.nl_pid != 0
    {
        return Err(unavailable());
    }
    usize::try_from(len)
        .ok()
        .filter(|len| *len <= reply.len())
        .ok_or_else(unavailable)
}

fn diag_socket() -> io::Result<OwnedFd> {
    // SAFETY: standard protocol constants. The descriptor is adopted on success.
    let raw = unsafe {
        libc::socket(
            libc::AF_NETLINK,
            libc::SOCK_RAW | libc::SOCK_CLOEXEC,
            libc::NETLINK_SOCK_DIAG,
        )
    };
    if raw < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: socket returned this new descriptor.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    configure_socket(raw)?;
    Ok(socket)
}

fn configure_socket(raw: RawFd) -> io::Result<()> {
    // SAFETY: all-zero is a valid sockaddr_nl with a kernel destination.
    let mut address: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
    address.nl_family = libc::AF_NETLINK as libc::sa_family_t;
    let timeout = libc::timeval {
        tv_sec: 0,
        tv_usec: 250_000,
    };
    let status = |result| {
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    };
    // SAFETY: address and timeout are initialized and their lengths are exact.
    unsafe {
        status(libc::setsockopt(
            raw,
            libc::SOL_SOCKET,
            libc::SO_RCVTIMEO,
            (&raw const timeout).cast(),
            size_of_val(&timeout) as libc::socklen_t,
        ))?;
        status(libc::connect(
            raw,
            (&raw const address).cast(),
            size_of_val(&address) as libc::socklen_t,
        ))
    }
}

fn diag_request(inode: u32) -> [u8; 40] {
    let mut message = [0_u8; 40];
    message[..4].copy_from_slice(&40_u32.to_ne_bytes());
    message[4..6].copy_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    message[6..8].copy_from_slice(&(libc::NLM_F_REQUEST as u16).to_ne_bytes());
    message[8..12].copy_from_slice(&1_u32.to_ne_bytes());
    message[16] = libc::AF_UNIX as u8;
    message[24..28].copy_from_slice(&inode.to_ne_bytes());
    message[28..32].copy_from_slice(&SHOW_PEER.to_ne_bytes());
    message[32..40].fill(u8::MAX); // No cookie. The local endpoint remains open.
    message
}

fn parse_peer(message: &[u8], inode: u32) -> Option<u32> {
    let offset = HEADER_SIZE + MESSAGE_SIZE;
    if message.len() < offset
        || u32::from_ne_bytes(message[..4].try_into().ok()?) as usize != message.len()
        || u16::from_ne_bytes(message[4..6].try_into().ok()?) != SOCK_DIAG_BY_FAMILY
        || u32::from_ne_bytes(message[8..12].try_into().ok()?) != 1
        || message[16] != libc::AF_UNIX as u8
        || message[17] != libc::SOCK_STREAM as u8
        || u32::from_ne_bytes(message[20..24].try_into().ok()?) != inode
    {
        return None;
    }
    let mut attributes = &message[offset..];
    while attributes.len() >= 4 {
        let len = u16::from_ne_bytes(attributes[..2].try_into().ok()?) as usize;
        let kind = u16::from_ne_bytes(attributes[2..4].try_into().ok()?);
        if len < 4 {
            return None;
        }
        if kind == PEER_ATTRIBUTE {
            let value = u32::from_ne_bytes(attributes.get(4..len)?.try_into().ok()?);
            return (value != 0).then_some(value);
        }
        attributes = attributes.get(len.next_multiple_of(4)..)?;
    }
    None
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
        assert_eq!(peer_inode(remote).unwrap(), local);
        drop(provider);
        // A child that another test starts holds a copy of the socket until its `exec` is done.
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
