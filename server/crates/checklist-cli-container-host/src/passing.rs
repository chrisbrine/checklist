//! Pass the shim's stdin and stdout to the host with `SCM_RIGHTS`.
//!
//! The shim sends one byte with both descriptors and then waits until the host
//! closes the socket. The host serves MCP on the received descriptors itself.
//! Each descriptor is a pipe end or an `AF_UNIX` stream socket (see `stdio`).

use crate::stdio::{Stdio, refused};
use std::{
    io,
    mem::{size_of, zeroed},
    os::{
        fd::{AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd},
        unix::net::UnixStream,
    },
};

const FDS: usize = 2;

/// Send `stdin` and `stdout` over `socket` for a fresh connection.
pub fn send_stdio(socket: &UnixStream, stdin: BorrowedFd<'_>, stdout: BorrowedFd<'_>) -> io::Result<()> {
    send_stdio_flag(socket, (stdin, stdout), false)
}

/// Send `stdin` and `stdout` over `socket`, marking whether the shim reconnected (CL-701).
pub(crate) fn send_stdio_flag(
    socket: &UnixStream, (stdin, stdout): (BorrowedFd<'_>, BorrowedFd<'_>), reconnected: bool,
) -> io::Result<()> {
    send_fds(socket, &[stdin.as_raw_fd(), stdout.as_raw_fd()], u8::from(reconnected))
}

fn send_fds(socket: &UnixStream, fds: &[RawFd], flag: u8) -> io::Result<()> {
    let mut byte = [flag];
    let mut iov = data(&mut byte);
    let mut space = control_buffer(fds.len());
    let message = message(&mut iov, &mut space);
    // SAFETY: the message points at live local buffers of the stated lengths.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&raw const message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(payload_len(fds.len())) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(header).cast(), fds.len());
        let sent = libc::sendmsg(socket.as_raw_fd(), &raw const message, 0);
        if sent != 1 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Receive the two descriptors that `send_stdio` sent: requests, replies, and whether
/// the shim marked this handoff as a reconnect after a host loss.
pub fn receive_stdio(socket: &UnixStream) -> io::Result<(Stdio, Stdio, bool)> {
    let mut byte = [0_u8; 1];
    let mut iov = data(&mut byte);
    let mut space = control_buffer(FDS);
    let mut message = message(&mut iov, &mut space);
    // SAFETY: the message points at live local buffers; the kernel fills the control data.
    let received = unsafe { libc::recvmsg(socket.as_raw_fd(), &raw mut message, cloexec_flag()) };
    // A failed call leaves the control length unchanged and installs nothing.
    let fds = if received < 0 {
        Vec::new()
    } else {
        installed(&message)
    };
    if received != 1 || message.msg_flags & libc::MSG_CTRUNC != 0 {
        return Err(refused());
    }
    let reconnected = match byte[0] {
        0 => false,
        1 => true,
        _ => return Err(refused()),
    };
    let [requests, replies]: [OwnedFd; FDS] = fds.try_into().map_err(|_| refused())?;
    let requests = Stdio::new(requests, libc::O_RDONLY)?;
    Ok((requests, Stdio::new(replies, libc::O_WRONLY)?, reconnected))
}

/// Own every descriptor in the received control data before any check.
fn installed(message: &libc::msghdr) -> Vec<OwnedFd> {
    let mut fds = Vec::new();
    // SAFETY: the kernel wrote the control data within `msg_controllen`.
    let mut header = unsafe { libc::CMSG_FIRSTHDR(message) };
    // SAFETY: a non-null header lies inside the control buffer.
    while !header.is_null() && unsafe { control_len(header) } >= header_len() {
        // SAFETY: `header` is a complete control header inside the received buffer.
        unsafe {
            take_rights(header, &mut fds);
            header = libc::CMSG_NXTHDR(message, header);
        }
    }
    fds
}

/// # Safety
///
/// `header` points at a complete control header of a received message.
unsafe fn take_rights(header: *const libc::cmsghdr, fds: &mut Vec<OwnedFd>) {
    // SAFETY: the caller's contract; the length covers only installed descriptors.
    unsafe {
        if (*header).cmsg_level != libc::SOL_SOCKET || (*header).cmsg_type != libc::SCM_RIGHTS {
            return;
        }
        let bytes = control_len(header).saturating_sub(header_len());
        let data = libc::CMSG_DATA(header).cast::<RawFd>();
        for index in 0..bytes / size_of::<RawFd>() {
            fds.push(OwnedFd::from_raw_fd(data.add(index).read_unaligned()));
        }
    }
}

/// # Safety
///
/// `header` points at a control header inside a message's control buffer.
unsafe fn control_len(header: *const libc::cmsghdr) -> usize {
    // SAFETY: the caller's contract. The field is `u32` on macOS and `usize` on Linux.
    unsafe { (*header).cmsg_len as _ }
}

/// The control header length before the descriptor data.
fn header_len() -> usize {
    // SAFETY: CMSG_LEN is a pure size computation.
    unsafe { libc::CMSG_LEN(0) as usize }
}

fn payload_len(count: usize) -> u32 {
    (count * size_of::<RawFd>()) as u32
}

fn control_buffer(count: usize) -> Vec<u8> {
    // SAFETY: CMSG_SPACE is a pure size computation.
    vec![0_u8; unsafe { libc::CMSG_SPACE(payload_len(count)) } as usize]
}

/// An empty message over one data byte and the control buffer `space`.
fn message(iov: &mut libc::iovec, space: &mut [u8]) -> libc::msghdr {
    // SAFETY: all-zero is a valid empty msghdr.
    let mut message: libc::msghdr = unsafe { zeroed() };
    message.msg_iov = iov;
    message.msg_iovlen = 1;
    message.msg_control = space.as_mut_ptr().cast();
    message.msg_controllen = space.len() as _;
    message
}

fn data(byte: &mut [u8; 1]) -> libc::iovec {
    libc::iovec {
        iov_base: byte.as_mut_ptr().cast(),
        iov_len: 1,
    }
}

#[cfg(target_os = "linux")]
fn cloexec_flag() -> libc::c_int {
    libc::MSG_CMSG_CLOEXEC
}

#[cfg(not(target_os = "linux"))]
fn cloexec_flag() -> libc::c_int {
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stdio::Kind;
    use std::{
        fs::File,
        io::{Read, Write},
        os::fd::AsFd,
    };

    #[test]
    fn host_receives_the_shim_pipes_and_refuses_a_plain_byte() {
        let (shim, host) = UnixStream::pair().unwrap();
        let (read, mut write) = std::io::pipe().unwrap();
        send_stdio(&shim, read.as_fd(), write.as_fd()).unwrap();
        let (stdin, stdout, reconnected) = receive_stdio(&host).unwrap();
        assert!(!reconnected);
        assert_eq!((stdin.kind, stdout.kind), (Kind::Pipe, Kind::Pipe));
        write.write_all(b"x").unwrap();
        let mut got = [0_u8; 1];
        File::from(stdin.fd).read_exact(&mut got).unwrap();
        assert_eq!(&got, b"x");
        File::from(stdout.fd).write_all(b"y").unwrap();
        (&shim).write_all(b"z").unwrap();
        assert!(receive_stdio(&host).is_err());
        let (read2, write2) = std::io::pipe().unwrap();
        send_stdio_flag(&shim, (read2.as_fd(), write2.as_fd()), true).unwrap();
        assert!(receive_stdio(&host).unwrap().2);
        send_fds(&shim, &[read2.as_raw_fd(), write2.as_raw_fd()], 2).unwrap();
        assert!(receive_stdio(&host).is_err());
    }

    /// The pipe's read end sees end of file only when no write end is open anywhere.
    fn writer_closed(read: &std::io::PipeReader) -> bool {
        // SAFETY: F_SETFL on an owned descriptor that the test holds.
        unsafe { libc::fcntl(read.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
        matches!((&mut &*read).read(&mut [0_u8; 1]), Ok(0))
    }

    #[test]
    fn refused_handoffs_close_every_received_descriptor() {
        // Linux truncates a third descriptor and installs two; other kernels differ.
        let counts: &[usize] = if cfg!(target_os = "linux") {
            &[1, 3]
        } else {
            &[1]
        };
        for count in counts {
            let (shim, host) = UnixStream::pair().unwrap();
            let (read, write) = std::io::pipe().unwrap();
            send_fds(&shim, &vec![write.as_raw_fd(); *count], 0).unwrap();
            drop(write);
            assert!(receive_stdio(&host).is_err(), "{count}");
            assert!(writer_closed(&read), "{count} descriptors leaked");
        }
        let (shim, host) = UnixStream::pair().unwrap();
        let (read, write) = std::io::pipe().unwrap();
        send_stdio(&shim, write.as_fd(), read.as_fd()).unwrap();
        drop(write);
        assert!(receive_stdio(&host).is_err(), "reversed pipe ends");
        assert!(writer_closed(&read), "reversed descriptors leaked");
    }

    #[test]
    fn a_peer_that_sends_nothing_times_out() {
        let (_shim, host) = UnixStream::pair().unwrap();
        host.set_read_timeout(Some(std::time::Duration::from_millis(100)))
            .unwrap();
        let start = std::time::Instant::now();
        assert!(receive_stdio(&host).is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
    }
}
