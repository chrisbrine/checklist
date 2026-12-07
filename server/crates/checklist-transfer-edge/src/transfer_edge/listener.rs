use super::Error;
use std::{
    io, mem,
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
    let family = socket_option(&fd, libc::SO_DOMAIN)?;
    if !matches!(family, libc::AF_INET | libc::AF_INET6)
        || socket_option(&fd, libc::SO_PROTOCOL)? != libc::IPPROTO_TCP
        || socket_option(&fd, libc::SO_TYPE)? != libc::SOCK_STREAM
    {
        return Err(Error::BadRequest);
    }
    let socket = std::net::TcpStream::from(fd);
    socket.peer_addr().map_err(|_| Error::BadRequest)?;
    socket.local_addr().map_err(|_| Error::BadRequest)?;
    socket
        .set_nonblocking(true)
        .map_err(|_| Error::BadRequest)?;
    TcpStream::from_std(socket).map_err(|_| Error::Unavailable)
}

fn socket_option(fd: &OwnedFd, option: libc::c_int) -> Result<libc::c_int, Error> {
    let mut value: libc::c_int = 0;
    let expected = mem::size_of_val(&value) as libc::socklen_t;
    let mut length = expected;
    // SAFETY: both output pointers are writable for the advertised size.
    let result = unsafe {
        libc::getsockopt(
            fd.as_raw_fd(),
            libc::SOL_SOCKET,
            option,
            (&mut value as *mut libc::c_int).cast(),
            &mut length,
        )
    };
    if result != 0 || length != expected {
        return Err(Error::BadRequest);
    }
    Ok(value)
}

fn receive(control: &UnixStream) -> io::Result<OwnedFd> {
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
    message.msg_controllen = control_length(mem::size_of_val(&ancillary))?;
    // SAFETY: recvmsg receives into the one byte and aligned ancillary buffers above.
    let n = unsafe {
        libc::recvmsg(
            control.as_raw_fd(),
            &mut message,
            libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC,
        )
    };
    if n == -1 {
        return Err(io::Error::last_os_error());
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
                invalid |= take_rights(part, &mut received)?;
            } else {
                invalid = true;
            }
            part = libc::CMSG_NXTHDR(&message, part);
        }
    }
    match received {
        Some(fd) if !invalid => Ok(fd),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

pub(super) fn control_length<T: TryInto<U>, U>(length: T) -> io::Result<U> {
    length
        .try_into()
        .map_err(|_| io::ErrorKind::InvalidData.into())
}

unsafe fn take_rights(
    part: *mut libc::cmsghdr,
    received: &mut Option<OwnedFd>,
) -> io::Result<bool> {
    // SAFETY: the caller supplies a kernel-validated SCM_RIGHTS message.
    unsafe {
        let length: usize = control_length((*part).cmsg_len)?;
        let prefix = control_length(libc::CMSG_LEN(0))?;
        let length = length
            .checked_sub(prefix)
            .ok_or(io::ErrorKind::InvalidData)?;
        let width = mem::size_of::<libc::c_int>();
        let descriptors = libc::CMSG_DATA(part).cast::<libc::c_int>();
        let mut invalid = !length.is_multiple_of(width);
        for i in 0..length / width {
            let fd = OwnedFd::from_raw_fd(descriptors.add(i).read());
            invalid |= received.replace(fd).is_some();
        }
        Ok(invalid)
    }
}
