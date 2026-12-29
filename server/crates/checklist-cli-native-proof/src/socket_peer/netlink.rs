//! Bounded per-netns `NETLINK_SOCK_DIAG` socket cache and wire protocol.

use super::unavailable;
use std::{
    collections::BTreeMap,
    io,
    mem::size_of_val,
    os::fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
    sync::{Arc, Mutex, OnceLock, PoisonError},
};

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const SHOW_PEER: u32 = 4;
const PEER_ATTRIBUTE: u16 = 2;
const HEADER_SIZE: usize = 16;
const MESSAGE_SIZE: usize = 16;
const MAX_CACHED_NETNS: usize = 64;

struct DiagSocket {
    fd: OwnedFd,
    seq: u32,
}

type NetnsSlot = (u64, Arc<Mutex<DiagSocket>>);

#[derive(Default)]
struct NetnsSockets {
    entries: BTreeMap<(u64, u64), NetnsSlot>,
    tick: u64,
}

fn netns_cache() -> &'static Mutex<NetnsSockets> {
    static CACHE: OnceLock<Mutex<NetnsSockets>> = OnceLock::new();
    CACHE.get_or_init(Mutex::default)
}

pub(super) fn query_netns(
    netns: (u64, u64),
    local: u32,
    open: impl FnOnce() -> io::Result<OwnedFd>,
) -> io::Result<u32> {
    let socket = get_or_open_socket(netns, open)?;
    let mut guard = socket.lock().unwrap_or_else(PoisonError::into_inner);
    match query_socket(&mut guard, local) {
        Ok(peer) => Ok(peer),
        Err(QueryError::NoPeer) => Err(unavailable()),
        Err(QueryError::Transport) => {
            drop(guard);
            evict_socket(netns, &socket);
            Err(unavailable())
        }
    }
}

#[cfg(test)]
pub(super) fn cached_fd_for(netns: (u64, u64)) -> Option<RawFd> {
    let cache = netns_cache().lock().unwrap_or_else(PoisonError::into_inner);
    let (_, sock) = cache.entries.get(&netns)?;
    let guard = sock.lock().unwrap_or_else(PoisonError::into_inner);
    Some(guard.fd.as_raw_fd())
}

fn get_or_open_socket(
    netns: (u64, u64),
    open: impl FnOnce() -> io::Result<OwnedFd>,
) -> io::Result<Arc<Mutex<DiagSocket>>> {
    {
        let mut cache = netns_cache().lock().unwrap_or_else(PoisonError::into_inner);
        cache.tick = cache.tick.wrapping_add(1);
        let tick = cache.tick;
        if let Some((seen, sock)) = cache.entries.get_mut(&netns) {
            *seen = tick;
            return Ok(Arc::clone(sock));
        }
    }
    let created = Arc::new(Mutex::new(DiagSocket {
        fd: open()?,
        seq: 0,
    }));
    let mut cache = netns_cache().lock().unwrap_or_else(PoisonError::into_inner);
    cache.tick = cache.tick.wrapping_add(1);
    let tick = cache.tick;
    if let Some((seen, existing)) = cache.entries.get_mut(&netns) {
        *seen = tick;
        return Ok(Arc::clone(existing));
    }
    if cache.entries.len() >= MAX_CACHED_NETNS
        && let Some((&oldest, _)) = cache.entries.iter().min_by_key(|(_, (t, _))| *t)
    {
        cache.entries.remove(&oldest);
    }
    cache.entries.insert(netns, (tick, Arc::clone(&created)));
    Ok(created)
}

fn evict_socket(netns: (u64, u64), expected: &Arc<Mutex<DiagSocket>>) {
    let mut cache = netns_cache().lock().unwrap_or_else(PoisonError::into_inner);
    if cache
        .entries
        .get(&netns)
        .is_some_and(|(_, existing)| Arc::ptr_eq(existing, expected))
    {
        cache.entries.remove(&netns);
    }
}

/// Run on a short-lived thread only: enter `net`, then make the netlink socket there.
pub(super) fn diag_socket_in(net: BorrowedFd<'_>) -> io::Result<OwnedFd> {
    // SAFETY: `net` is an open namespace file; only the calling thread changes namespace.
    if unsafe { libc::setns(net.as_raw_fd(), libc::CLONE_NEWNET) } != 0 {
        return Err(io::Error::last_os_error());
    }
    diag_socket()
}

pub(super) fn diag_socket() -> io::Result<OwnedFd> {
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

enum QueryError {
    NoPeer,
    Transport,
}

fn query_socket(socket: &mut DiagSocket, local: u32) -> Result<u32, QueryError> {
    socket.seq = socket.seq.wrapping_add(1).max(1);
    let seq = socket.seq;
    let request = diag_request(local, seq);
    // SAFETY: the connected kernel socket and request buffer are valid.
    let wrote = unsafe {
        libc::send(
            socket.fd.as_raw_fd(),
            request.as_ptr().cast(),
            request.len(),
            0,
        )
    };
    if wrote != request.len() as isize {
        return Err(QueryError::Transport);
    }
    let mut reply = [0_u8; 128];
    let len = recv_kernel(socket.fd.as_raw_fd(), &mut reply).map_err(|_| QueryError::Transport)?;
    let msg = &reply[..len];
    if reply_seq(msg) != Some(seq) {
        return Err(QueryError::Transport);
    }
    parse_peer(msg, local, seq).ok_or(QueryError::NoPeer)
}

fn reply_seq(message: &[u8]) -> Option<u32> {
    if message.len() < HEADER_SIZE
        || u32::from_ne_bytes(message[..4].try_into().ok()?) as usize != message.len()
    {
        return None;
    }
    Some(u32::from_ne_bytes(message[8..12].try_into().ok()?))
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

fn diag_request(inode: u32, seq: u32) -> [u8; 40] {
    let mut message = [0_u8; 40];
    message[..4].copy_from_slice(&40_u32.to_ne_bytes());
    message[4..6].copy_from_slice(&SOCK_DIAG_BY_FAMILY.to_ne_bytes());
    message[6..8].copy_from_slice(&(libc::NLM_F_REQUEST as u16).to_ne_bytes());
    message[8..12].copy_from_slice(&seq.to_ne_bytes());
    message[16] = libc::AF_UNIX as u8;
    message[24..28].copy_from_slice(&inode.to_ne_bytes());
    message[28..32].copy_from_slice(&SHOW_PEER.to_ne_bytes());
    message[32..40].fill(u8::MAX); // No cookie. The local endpoint remains open.
    message
}

fn parse_peer(message: &[u8], inode: u32, seq: u32) -> Option<u32> {
    let offset = HEADER_SIZE + MESSAGE_SIZE;
    if !valid_diag_header(message, offset, inode, seq) {
        return None;
    }
    find_peer_attr(&message[offset..])
}

fn valid_diag_header(message: &[u8], offset: usize, inode: u32, seq: u32) -> bool {
    let Some(head) = message.get(..offset) else {
        return false;
    };
    let u32_at = |i: usize| u32::from_ne_bytes([head[i], head[i + 1], head[i + 2], head[i + 3]]);
    let kind = u16::from_ne_bytes([head[4], head[5]]);
    u32_at(0) as usize == message.len()
        && kind == SOCK_DIAG_BY_FAMILY
        && u32_at(8) == seq
        && head[16] == libc::AF_UNIX as u8
        && head[17] == libc::SOCK_STREAM as u8
        && u32_at(20) == inode
}

fn find_peer_attr(mut attributes: &[u8]) -> Option<u32> {
    while attributes.len() >= 4 {
        let len = u16::from_ne_bytes([attributes[0], attributes[1]]) as usize;
        let kind = u16::from_ne_bytes([attributes[2], attributes[3]]);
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
