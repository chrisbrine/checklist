use super::*;
use std::{
    io::Write,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd},
        unix::{
            ffi::OsStrExt,
            net::{UnixDatagram, UnixListener as StdUnixListener, UnixStream as StdUnixStream},
        },
    },
    path::{Path, PathBuf},
};
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn listening_unix_stream_reaches_ready() {
    let path = socket_path();
    let socket = StdUnixListener::bind(&path).unwrap();
    let mut output = Vec::new();
    claude_start(socket.into_raw_fd(), &mut output, |listener| {
        assert_eq!(listener.local_addr()?.as_pathname(), Some(path.as_path()));
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(output, b"{\"ready\":true}\n");
}

#[tokio::test]
async fn queued_callback_is_available_after_ready() {
    let path = socket_path();
    let socket = StdUnixListener::bind(&path).unwrap();
    let mut peer = StdUnixStream::connect(&path).unwrap();
    peer.write_all(b"callback").unwrap();
    let mut output = Vec::new();
    let (mut listener, ()) = claude_start(socket.into_raw_fd(), &mut output, |_| Ok(()))
        .await
        .unwrap();
    assert_eq!(output, b"{\"ready\":true}\n");

    timeout(Duration::from_secs(1), async {
        let mut stream = listener.accept().await.unwrap();
        let mut message = [0; 8];
        stream.read_exact(&mut message).await.unwrap();
        assert_eq!(&message, b"callback");
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn bound_unix_stream_is_refused_before_ready() {
    let socket = bound_stream(&socket_path());
    let error = refused_before_ready(socket.into_raw_fd()).await;
    assert_eq!(error.raw_os_error(), Some(libc::EINVAL));
}

#[tokio::test]
async fn unix_datagram_is_refused_before_ready() {
    let socket = UnixDatagram::unbound().unwrap();
    let error = refused_before_ready(socket.into_raw_fd()).await;
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[tokio::test]
async fn tcp_listener_is_refused_before_ready() {
    let socket = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let error = refused_before_ready(socket.into_raw_fd()).await;
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

async fn refused_before_ready(fd: RawFd) -> io::Error {
    let mut output = Vec::new();
    let result = claude_start::<()>(fd, &mut output, |_| {
        panic!("an invalid socket reached provider registration")
    })
    .await;
    assert!(output.is_empty());
    result.err().expect("an invalid socket reached ready")
}

fn socket_path() -> PathBuf {
    let id = Uuid::new_v4().simple().to_string();
    std::env::temp_dir().join(format!("cl-uds-{}", &id[..12]))
}

fn bound_stream(path: &Path) -> OwnedFd {
    // SAFETY: socket takes only numeric arguments and returns a new descriptor.
    let fd = unsafe { libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0) };
    assert!(fd >= 3, "{}", io::Error::last_os_error());
    // SAFETY: fd is open and owned by this fixture. Zero is valid for sockaddr_un.
    let (socket, mut address) = unsafe {
        (
            OwnedFd::from_raw_fd(fd),
            std::mem::zeroed::<libc::sockaddr_un>(),
        )
    };
    address.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let path = path.as_os_str().as_bytes();
    assert!(path.len() < address.sun_path.len());
    for (slot, &byte) in address.sun_path.iter_mut().zip(path) {
        *slot = byte as libc::c_char;
    }
    let length = std::mem::offset_of!(libc::sockaddr_un, sun_path) + path.len() + 1;
    // SAFETY: address is initialized and length includes the path and terminator.
    let result = unsafe {
        libc::bind(
            socket.as_raw_fd(),
            (&raw const address).cast(),
            length as libc::socklen_t,
        )
    };
    assert_eq!(result, 0, "{}", io::Error::last_os_error());
    socket
}
