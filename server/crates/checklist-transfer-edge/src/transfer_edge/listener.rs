use super::Error;
use std::{
    mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};
use tokio::{
    io::Interest,
    net::{TcpStream, UnixStream},
};

/// Accept one already-connected socket from the dedicated Caddy app. The path
/// lives under a restricted directory and the OS-assigned peer UID is also checked.
pub async fn accept_caddy_socket(control: UnixStream, caddy_uid: u32) -> Result<TcpStream, Error> {
    if control.peer_cred().map_err(|_| Error::Forbidden)?.uid() != caddy_uid {
        return Err(Error::Forbidden);
    }
    let fd = loop {
        control.readable().await.map_err(|_| Error::Closed)?;
        match control.try_io(Interest::READABLE, || receive(&control)) {
            Ok(fd) => break fd,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
            Err(_) => return Err(Error::BadRequest),
        }
    };
    let socket = std::net::TcpStream::from(fd);
    socket
        .set_nonblocking(true)
        .map_err(|_| Error::BadRequest)?;
    socket.peer_addr().map_err(|_| Error::BadRequest)?;
    socket.local_addr().map_err(|_| Error::BadRequest)?;
    TcpStream::from_std(socket).map_err(|_| Error::Unavailable)
}

fn receive(control: &UnixStream) -> std::io::Result<OwnedFd> {
    let mut marker = [0u8; 1];
    let mut payload = libc::iovec {
        iov_base: marker.as_mut_ptr().cast(),
        iov_len: marker.len(),
    };
    // Aligned for cmsghdr and enough for a small descriptor vector.
    let mut ancillary = [0usize; 8];
    // SAFETY: a zeroed msghdr is a valid empty message; all borrowed buffers
    // remain alive and writable through recvmsg and CMSG traversal.
    let mut message: libc::msghdr = unsafe { mem::zeroed() };
    message.msg_iov = &mut payload;
    message.msg_iovlen = 1;
    message.msg_control = ancillary.as_mut_ptr().cast();
    message.msg_controllen = mem::size_of_val(&ancillary);
    // SAFETY: recvmsg receives into the one byte and aligned ancillary buffers above.
    let n = unsafe {
        libc::recvmsg(
            control.as_raw_fd(),
            &mut message,
            libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
        )
    };
    if n == -1 {
        return Err(std::io::Error::last_os_error());
    }

    let mut received = None;
    let mut invalid = n != 1 || marker != [1] || message.msg_flags & libc::MSG_CTRUNC != 0;
    // SAFETY: the kernel constructs the aligned, bounded control messages. CMSG traversal
    // stops at the end of msg_controllen. Each rights fd is owned by this process on receipt.
    unsafe {
        let mut part = libc::CMSG_FIRSTHDR(&message);
        while !part.is_null() {
            let header = &*part;
            if header.cmsg_level == libc::SOL_SOCKET && header.cmsg_type == libc::SCM_RIGHTS {
                let length = header.cmsg_len - libc::CMSG_LEN(0) as usize;
                let descriptors = libc::CMSG_DATA(part).cast::<libc::c_int>();
                for i in 0..length / mem::size_of::<libc::c_int>() {
                    let fd = OwnedFd::from_raw_fd(descriptors.add(i).read());
                    invalid |= received.replace(fd).is_some();
                }
            } else {
                invalid = true;
            }
            part = libc::CMSG_NXTHDR(&message, part);
        }
    }
    match received {
        Some(fd) if !invalid => Ok(fd),
        _ => Err(std::io::ErrorKind::InvalidData.into()),
    }
}
