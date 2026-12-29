//! Platform-generic local broker stream abstraction (`UnixStream` on Unix, `DuplexStream` on Windows).

pub(super) use checklist_client::transport::LocalStream;
use std::io;

pub(super) fn discover_broker() -> io::Result<Option<LocalStream>> {
    let Some(value) = std::env::var_os("CHECKLIST_BROKER_FD") else {
        return Ok(None);
    };
    #[cfg(unix)]
    {
        let fd = value
            .to_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| io::Error::other("invalid Checklist broker descriptor"))?;
        let socket = crate::machine::broker_stream(fd)?;
        #[cfg(target_os = "macos")]
        super::supervised::verify_supervisor(&socket)?;
        Ok(Some(socket))
    }
    #[cfg(not(unix))]
    {
        let _ = value;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Checklist broker file descriptors require Unix",
        ))
    }
}

#[cfg(unix)]
pub(super) type StreamRead = tokio::net::unix::OwnedReadHalf;
#[cfg(unix)]
pub(super) type StreamWrite = tokio::net::unix::OwnedWriteHalf;

#[cfg(unix)]
pub(super) fn split_stream(stream: LocalStream) -> (StreamRead, StreamWrite) {
    stream.into_split()
}

#[cfg(unix)]
pub(super) fn stream_pair() -> io::Result<(LocalStream, LocalStream)> {
    LocalStream::pair()
}

#[cfg(unix)]
pub(super) fn peer_closed(reader: &mut StreamRead) -> bool {
    use std::os::fd::AsRawFd;
    let fd = reader.as_ref().as_raw_fd();
    let mut byte = 0_u8;
    // SAFETY: `fd` is this channel's live socket; `MSG_PEEK` leaves buffered data intact.
    let n = unsafe {
        libc::recv(
            fd,
            (&raw mut byte).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    let kind = (n < 0).then(|| io::Error::last_os_error().kind());
    !matches!(
        kind,
        Some(io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
    )
}

#[cfg(windows)]
pub(super) struct StreamRead {
    inner: tokio::io::ReadHalf<LocalStream>,
    closed_or_stray: bool,
}

#[cfg(windows)]
impl tokio::io::AsyncRead for StreamRead {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

#[cfg(windows)]
pub(super) type StreamWrite = tokio::io::WriteHalf<LocalStream>;

#[cfg(windows)]
pub(super) fn split_stream(stream: LocalStream) -> (StreamRead, StreamWrite) {
    let (inner, writer) = tokio::io::split(stream);
    (
        StreamRead {
            inner,
            closed_or_stray: false,
        },
        writer,
    )
}

#[cfg(windows)]
pub(super) fn stream_pair() -> io::Result<(LocalStream, LocalStream)> {
    Ok(tokio::io::duplex(256 * 1024))
}

#[cfg(windows)]
pub(super) fn peer_closed(reader: &mut StreamRead) -> bool {
    use std::pin::Pin;
    use std::task::{Context, Poll, Waker};
    use tokio::io::{AsyncRead, ReadBuf};

    if reader.closed_or_stray {
        return true;
    }
    let mut byte = [0_u8; 1];
    let mut buf = ReadBuf::new(&mut byte);
    let waker = Waker::noop();
    let mut cx = Context::from_waker(waker);
    match Pin::new(&mut reader.inner).poll_read(&mut cx, &mut buf) {
        Poll::Pending => false,
        Poll::Ready(_) => {
            reader.closed_or_stray = true;
            true
        }
    }
}
