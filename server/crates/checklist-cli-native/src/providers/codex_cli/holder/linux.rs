use super::super::peer::Peer;
use super::{unavailable, verify_inventory};
use std::{
    fs, io,
    mem::size_of_val,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
    path::Path,
};
use tokio::net::UnixStream;

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const SHOW_PEER: u32 = 4;
const PEER_ATTRIBUTE: u16 = 2;
const HEADER_SIZE: usize = 16;
const MESSAGE_SIZE: usize = 16;

/// The socket's PID credential names its opener. The diagnostic inode identifies
/// its actual remote endpoint, which can outlive or move away from that opener.
pub(crate) struct ChannelOwner {
    socket: OwnedFd,
    inode: u32,
    peer_inode: u32,
}

impl ChannelOwner {
    pub(crate) fn pin(socket: &UnixStream) -> io::Result<Self> {
        let fd = socket.as_raw_fd();
        let name = fs::read_link(format!("/proc/self/fd/{fd}"))?;
        let inode = name
            .as_os_str()
            .as_encoded_bytes()
            .strip_prefix(b"socket:[")
            .and_then(|bytes| bytes.strip_suffix(b"]"))
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|bytes| bytes.parse::<u32>().ok())
            .filter(|inode| *inode != 0)
            .ok_or_else(unavailable)?;
        Ok(Self {
            socket: socket.as_fd().try_clone_to_owned()?,
            inode,
            peer_inode: peer_inode(inode)?,
        })
    }

    pub(crate) fn verify(&self, expected: &Peer) -> io::Result<()> {
        // Keep the local endpoint pinned across the kernel query and inventory.
        let _socket = self.socket.as_fd();
        expected.live()?;
        verify_inventory(Path::new("/proc"), expected.pid, self.peer_inode)?;
        if peer_inode(self.inode)? != self.peer_inode {
            return Err(unavailable());
        }
        expected.live()
    }
}

fn peer_inode(local: u32) -> io::Result<u32> {
    let socket = diag_socket()?;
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

    #[tokio::test]
    async fn linux_broker_kernel_query_pins_the_connected_peer_inode() {
        let (broker, shim) = UnixStream::pair().unwrap();
        let pins = ChannelOwner::pin(&broker).unwrap();
        let other = ChannelOwner::pin(&shim).unwrap();
        assert_eq!(pins.peer_inode, other.inode);
        assert_eq!(other.peer_inode, pins.inode);
        drop((shim, other));
        assert!(peer_inode(pins.inode).is_err());
    }
}
