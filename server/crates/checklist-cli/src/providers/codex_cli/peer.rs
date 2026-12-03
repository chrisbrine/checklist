use super::proof_refused;
use std::{
    io,
    mem::{size_of, zeroed},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
};
use tokio::net::UnixStream;

pub(super) struct Peer {
    pub(super) pid: i32,
    pub(super) uid: u32,
    process: OwnedFd,
}

impl Peer {
    pub(super) fn identify(socket: &UnixStream) -> io::Result<Self> {
        let credential = socket.peer_cred()?;
        let mut fd: libc::c_int = -1;
        let mut size = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: fd and size point to writable storage for this socket option.
        let result = unsafe {
            libc::getsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERPIDFD,
                (&mut fd as *mut libc::c_int).cast(),
                &mut size,
            )
        };
        if result != 0 || fd < 0 {
            return Err(proof_refused());
        }
        // SAFETY: SO_PEERPIDFD returned a new owned, close-on-exec descriptor.
        let process = unsafe { OwnedFd::from_raw_fd(fd) };
        Ok(Self {
            pid: credential.pid().ok_or_else(proof_refused)?,
            uid: credential.uid(),
            process,
        })
    }

    pub(super) fn live(&self) -> io::Result<()> {
        let mut fd = libc::pollfd {
            fd: self.process.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: fd describes one live pollfd. Timeout 0 never blocks.
        if unsafe { libc::poll(&mut fd, 1, 0) } != 0 {
            return Err(proof_refused());
        }
        Ok(())
    }

    pub(super) fn arm(socket: &UnixStream) -> io::Result<()> {
        let enabled: libc::c_int = 1;
        // SAFETY: enabled is a correctly sized, live socket-option value.
        let result = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PASSCRED,
                (&enabled as *const libc::c_int).cast(),
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(super) fn read(&self, socket: RawFd, buffer: &mut [u8]) -> io::Result<usize> {
        #[repr(C)]
        struct Control {
            _alignment: [libc::cmsghdr; 0],
            // SAFETY: CMSG_SPACE is arithmetic on a fixed ABI size.
            bytes: [u8; unsafe { libc::CMSG_SPACE(size_of::<libc::ucred>() as u32) } as usize],
        }
        let mut control = Control {
            _alignment: [],
            bytes: [0; size_of::<Control>()],
        };
        let mut io = libc::iovec {
            iov_base: buffer.as_mut_ptr().cast(),
            iov_len: buffer.len(),
        };
        // SAFETY: null pointers and zero lengths are valid for unused msghdr fields.
        let mut message: libc::msghdr = unsafe { zeroed() };
        message.msg_iov = &mut io;
        message.msg_iovlen = 1;
        message.msg_control = control.bytes.as_mut_ptr().cast();
        message.msg_controllen = control.bytes.len();
        // SAFETY: the message, iovec, payload and aligned ancillary buffer remain alive.
        let read = unsafe { libc::recvmsg(socket, &mut message, libc::MSG_CMSG_CLOEXEC) };
        if read < 0 {
            return Err(io::Error::last_os_error());
        }
        if read == 0 {
            return Ok(0);
        }
        let mut matched = false;
        let mut foreign = message.msg_flags & libc::MSG_CTRUNC != 0;
        // SAFETY: the kernel initialized the returned control messages and lengths.
        // CMSG_NXTHDR stays within the declared buffer. Unexpected received FDs
        // are owned by this process and closed as given, even on refusal.
        unsafe {
            let mut record = libc::CMSG_FIRSTHDR(&message);
            while let Some(header) = record.as_ref() {
                let data = libc::CMSG_DATA(record);
                if header.cmsg_level == libc::SOL_SOCKET
                    && header.cmsg_type == libc::SCM_CREDENTIALS
                    && header.cmsg_len == libc::CMSG_LEN(size_of::<libc::ucred>() as u32) as usize
                {
                    let credentials = data.cast::<libc::ucred>().read_unaligned();
                    foreign |=
                        matched || credentials.pid != self.pid || credentials.uid != self.uid;
                    matched = true;
                } else {
                    foreign = true;
                    if header.cmsg_level == libc::SOL_SOCKET && header.cmsg_type == libc::SCM_RIGHTS
                    {
                        let size = header.cmsg_len - libc::CMSG_LEN(0) as usize;
                        for offset in 0..size / size_of::<RawFd>() {
                            drop(OwnedFd::from_raw_fd(
                                data.cast::<RawFd>().add(offset).read_unaligned(),
                            ));
                        }
                    }
                }
                record = libc::CMSG_NXTHDR(&message, record);
            }
        }
        if foreign || !matched {
            return Err(proof_refused());
        }
        Ok(read as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncWriteExt, Interest};

    #[tokio::test]
    async fn socket_frames_require_the_original_kernel_sender() {
        let (receiver, mut sender) = UnixStream::pair().unwrap();
        let mut peer = Peer::identify(&receiver).unwrap();
        peer.live().unwrap();
        Peer::arm(&receiver).unwrap();
        let mut buffer = [0; 16];
        sender.write_all(b"one").await.unwrap();
        let read = receiver
            .async_io(Interest::READABLE, || {
                peer.read(receiver.as_raw_fd(), &mut buffer)
            })
            .await
            .unwrap();
        assert_eq!(&buffer[..read], b"one");
        peer.pid = 0;
        sender.write_all(b"two").await.unwrap();
        let result = receiver
            .async_io(Interest::READABLE, || {
                peer.read(receiver.as_raw_fd(), &mut buffer)
            })
            .await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
