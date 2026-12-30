use super::proof_refused;
use std::{
    io,
    mem::{size_of, zeroed},
    os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
};
use tokio::{
    io::{AsyncRead, Interest, ReadBuf},
    net::{UnixStream, unix::OwnedReadHalf},
};

pub(crate) struct Peer {
    pub(super) pid: i32,
    pub(super) uid: u32,
    process: OwnedFd,
}

impl Peer {
    pub(crate) fn identify(socket: &UnixStream) -> io::Result<Self> {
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

    pub(crate) fn live(&self) -> io::Result<()> {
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

    pub(crate) fn arm(socket: &UnixStream) -> io::Result<()> {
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

    fn read(&self, socket: RawFd, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: CMSG_SPACE is arithmetic on one fixed Linux ucred record.
        const CONTROL_BYTES: u16 =
            unsafe { libc::CMSG_SPACE(size_of::<libc::ucred>() as u32) } as u16;
        #[repr(C)]
        struct Control {
            _alignment: [libc::cmsghdr; 0],
            bytes: [u8; CONTROL_BYTES as usize],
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
        // GNU uses size_t for this field and musl uses socklen_t.
        message.msg_controllen = CONTROL_BYTES.into();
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
                let length = header.cmsg_len as u64;
                if header.cmsg_level == libc::SOL_SOCKET
                    && header.cmsg_type == libc::SCM_CREDENTIALS
                    && length == u64::from(libc::CMSG_LEN(size_of::<libc::ucred>() as u32))
                {
                    let credentials = data.cast::<libc::ucred>().read_unaligned();
                    foreign |=
                        matched || credentials.pid != self.pid || credentials.uid != self.uid;
                    matched = true;
                } else {
                    foreign = true;
                    if header.cmsg_level == libc::SOL_SOCKET && header.cmsg_type == libc::SCM_RIGHTS
                    {
                        close_received_fds(data.cast(), length);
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

/// The caller supplies the data and length of a kernel-initialized SCM_RIGHTS record.
unsafe fn close_received_fds(data: *const RawFd, length: u64) {
    // SAFETY: the header length comes from recvmsg and these descriptors belong to us.
    unsafe {
        let size = (length - u64::from(libc::CMSG_LEN(0))) as usize;
        for offset in 0..size / size_of::<RawFd>() {
            drop(OwnedFd::from_raw_fd(data.add(offset).read_unaligned()));
        }
    }
}

pub(crate) struct PeerInput {
    reader: OwnedReadHalf,
    peer: Arc<Peer>,
}

impl PeerInput {
    pub(crate) fn new(reader: OwnedReadHalf, peer: Arc<Peer>) -> Self {
        Self { reader, peer }
    }
}

impl AsyncRead for PeerInput {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.peer.live()?;
        poll_peer_read(&self.peer, self.reader.as_ref(), cx, buf)
    }
}

fn poll_peer_read(
    peer: &Peer,
    stream: &UnixStream,
    cx: &mut Context<'_>,
    buf: &mut ReadBuf<'_>,
) -> Poll<io::Result<()>> {
    loop {
        ready!(stream.poll_read_ready(cx))?;
        let fd = stream.as_raw_fd();
        let bytes = buf.initialize_unfilled();
        let result = stream.try_io(Interest::READABLE, || peer.read(fd, bytes));
        if result
            .as_ref()
            .is_err_and(|error| error.kind() == io::ErrorKind::WouldBlock)
        {
            continue;
        }
        buf.advance(result?);
        return Poll::Ready(Ok(()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, Interest};

    #[tokio::test]
    async fn linux_broker_legacy_reader_requires_the_pinned_sender() {
        let (receiver, mut sender) = UnixStream::pair().unwrap();
        let peer = Arc::new(Peer::identify(&receiver).unwrap());
        Peer::arm(&receiver).unwrap();
        let (reader, _writer) = receiver.into_split();
        let mut reader = PeerInput::new(reader, peer);
        sender.write_all(b"one").await.unwrap();
        let mut result = [0; 3];
        reader.read_exact(&mut result).await.unwrap();
        assert_eq!(&result, b"one");

        Arc::get_mut(&mut reader.peer).unwrap().pid = 0;
        sender.write_all(b"two").await.unwrap();
        let error = reader.read_exact(&mut result).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }

    async fn read_peer_frame(
        receiver: &UnixStream,
        peer: &Peer,
        buffer: &mut [u8],
    ) -> io::Result<usize> {
        receiver
            .async_io(Interest::READABLE, || {
                peer.read(receiver.as_raw_fd(), buffer)
            })
            .await
    }

    #[tokio::test]
    async fn socket_frames_require_the_original_kernel_sender() {
        let (receiver, mut sender) = UnixStream::pair().unwrap();
        let mut peer = Peer::identify(&receiver).unwrap();
        peer.live().unwrap();
        Peer::arm(&receiver).unwrap();
        let mut buffer = [0; 16];
        sender.write_all(b"one").await.unwrap();
        let read = read_peer_frame(&receiver, &peer, &mut buffer)
            .await
            .unwrap();
        assert_eq!(&buffer[..read], b"one");
        peer.pid = 0;
        sender.write_all(b"two").await.unwrap();
        let result = read_peer_frame(&receiver, &peer, &mut buffer).await;
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }
}
