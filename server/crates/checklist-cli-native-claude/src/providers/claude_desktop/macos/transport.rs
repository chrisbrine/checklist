//! Relay bytes only while the endpoint and signed process remain pinned.

use super::super::DELIVERY_DEADLINE;
use super::{Endpoint, Peer, PeerWrite, process_start, processes, signature};
use std::{
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    time::Duration,
};
use tokio::{
    net::UnixStream,
    time::{Instant, timeout_at},
};

pub(super) fn verified_peer(socket: &UnixStream) -> Option<Peer> {
    let mut pid: libc::pid_t = 0;
    let mut uid: libc::uid_t = 0;
    let mut gid: libc::gid_t = 0;
    let mut length = std::mem::size_of_val(&pid) as libc::socklen_t;
    let fd = socket.as_raw_fd();
    // SAFETY: the socket remains borrowed, and every output has its declared
    // writable size. LOCAL_PEERPID is supplied by the connected socket.
    if unsafe { libc::getsockopt(fd, libc::SOL_LOCAL, libc::LOCAL_PEERPID,
        (&mut pid as *mut libc::pid_t).cast(), &mut length) } != 0
        || usize::try_from(length).ok()? != std::mem::size_of_val(&pid)
        // SAFETY: uid and gid are initialized writable outputs for the borrowed fd.
        || unsafe { libc::getpeereid(fd, &mut uid, &mut gid) } != 0
    {
        return None;
    }
    let pid = u32::try_from(pid).ok()?;
    let (process_uid, started_at) = process_start(pid)?;
    (uid == process_uid && started_at != 0).then_some(Peer {
        pid,
        uid,
        started_at,
    })
}

pub(super) async fn write(
    endpoint: &Endpoint,
    frame: &[u8],
    binding_current: impl Fn() -> bool,
) -> PeerWrite {
    let Some(executable) = processes::executable(endpoint.peer.pid) else {
        return PeerWrite::RefusedBeforeWrite;
    };
    let signed_peer = || {
        binding_current()
            && process_start(endpoint.peer.pid)
                == Some((endpoint.peer.uid, endpoint.peer.started_at))
            && processes::executable(endpoint.peer.pid).as_ref() == Some(&executable)
            && signature::verifies(endpoint.peer.pid, &executable, true)
            && process_start(endpoint.peer.pid)
                == Some((endpoint.peer.uid, endpoint.peer.started_at))
            && processes::executable(endpoint.peer.pid).as_ref() == Some(&executable)
    };
    write_verified(endpoint, frame, signed_peer).await
}

async fn write_verified(
    endpoint: &Endpoint,
    frame: &[u8],
    signed_peer: impl Fn() -> bool,
) -> PeerWrite {
    let deadline = Instant::now() + Duration::from_secs(5);
    let deadline = DELIVERY_DEADLINE
        .try_with(|lease| deadline.min(Instant::from_std(*lease)))
        .unwrap_or(deadline);
    let current_endpoint = || {
        std::fs::symlink_metadata(&endpoint.path).is_ok_and(|m| {
            m.file_type().is_socket()
                && m.uid() == endpoint.peer.uid
                && m.dev() == endpoint.device
                && m.ino() == endpoint.inode
        })
    };
    if frame.is_empty()
        || frame.len() > 256 * 1024
        || !signed_peer()
        || !current_endpoint()
        || Instant::now() >= deadline
    {
        return PeerWrite::RefusedBeforeWrite;
    }
    let Ok(Ok(socket)) = timeout_at(deadline, UnixStream::connect(&endpoint.path)).await else {
        return PeerWrite::RefusedBeforeWrite;
    };
    let connected =
        || signed_peer() && current_endpoint() && verified_peer(&socket) == Some(endpoint.peer);
    write_checked(&socket, frame, deadline, connected).await
}

async fn write_checked(
    socket: &UnixStream,
    frame: &[u8],
    deadline: Instant,
    connected: impl Fn() -> bool,
) -> PeerWrite {
    let mut remaining = frame;
    while !remaining.is_empty() {
        if !matches!(timeout_at(deadline, socket.writable()).await, Ok(Ok(())))
            || !connected()
            || Instant::now() >= deadline
        {
            break;
        }
        match socket.try_write(remaining) {
            Ok(0) => break,
            Ok(written) => remaining = &remaining[written..],
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => (),
            Err(_) => break,
        }
    }
    if remaining.len() == frame.len() {
        PeerWrite::RefusedBeforeWrite
    } else if remaining.is_empty() && connected() {
        PeerWrite::Written
    } else {
        PeerWrite::Uncertain
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tokio::{io::AsyncReadExt, net::UnixListener};

    struct SocketFixture {
        listener: UnixListener,
        endpoint: Endpoint,
    }

    impl SocketFixture {
        fn new() -> Self {
            let path = std::path::Path::new("/tmp")
                .join(format!("cl-proof-{}.sock", uuid::Uuid::new_v4()));
            let listener = UnixListener::bind(&path).unwrap();
            let metadata = std::fs::symlink_metadata(&path).unwrap();
            let pid = std::process::id();
            let (uid, started_at) = process_start(pid).unwrap();
            Self {
                listener,
                endpoint: Endpoint {
                    conversation: uuid::Uuid::new_v4(),
                    peer: Peer {
                        pid,
                        uid,
                        started_at,
                    },
                    path,
                    device: metadata.dev(),
                    inode: metadata.ino(),
                },
            }
        }
    }

    impl Drop for SocketFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.endpoint.path);
        }
    }

    #[tokio::test]
    async fn claude_relay_expired_lease_refuses_before_connect() {
        let fixture = SocketFixture::new();
        let expired = std::time::Instant::now();
        let result = DELIVERY_DEADLINE
            .scope(
                expired,
                write_verified(&fixture.endpoint, b"fixture\n", || true),
            )
            .await;
        assert!(matches!(result, PeerWrite::RefusedBeforeWrite));
        assert!(
            timeout_at(Instant::now(), fixture.listener.accept())
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn claude_relay_expired_lease_while_checking_peer_writes_no_bytes() {
        let (sender, mut receiver) = UnixStream::pair().unwrap();
        let deadline = Instant::now() + Duration::from_millis(10);
        let result = write_checked(&sender, b"fixture\n", deadline, late_peer_check).await;
        assert!(matches!(result, PeerWrite::RefusedBeforeWrite));
        drop(sender);
        assert_eq!(receiver.read(&mut [0; 1]).await.unwrap(), 0);
    }

    fn late_peer_check() -> bool {
        std::thread::sleep(Duration::from_millis(15));
        true
    }

    #[tokio::test]
    async fn claude_relay_partial_write_at_lease_expiry_is_uncertain() {
        let (sender, mut receiver) = UnixStream::pair().unwrap();
        let size: libc::c_int = 4096;
        // SAFETY: the borrowed socket is live and the size points to one initialized integer.
        let status = unsafe {
            libc::setsockopt(
                sender.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_SNDBUF,
                (&size as *const libc::c_int).cast(),
                std::mem::size_of_val(&size) as libc::socklen_t,
            )
        };
        assert_eq!(status, 0);
        let frame = vec![b'x'; 256 * 1024];
        let deadline = Instant::now() + Duration::from_millis(100);
        let result = write_checked(&sender, &frame, deadline, || true).await;
        assert!(matches!(result, PeerWrite::Uncertain));
        drop(sender);
        let mut received = Vec::new();
        receiver.read_to_end(&mut received).await.unwrap();
        assert!(!received.is_empty());
        assert!(received.len() < frame.len());
    }

    #[tokio::test]
    async fn claude_relay_requires_signature_before_and_after_write() {
        assert!(matches!(
            write_with_failed_check(1).await,
            PeerWrite::RefusedBeforeWrite
        ));
        assert!(matches!(
            write_with_failed_check(2).await,
            PeerWrite::RefusedBeforeWrite
        ));
        assert!(matches!(
            write_with_failed_check(3).await,
            PeerWrite::Uncertain
        ));
        assert!(matches!(
            write_with_failed_check(4).await,
            PeerWrite::Written
        ));
    }

    async fn write_with_failed_check(failed_check: usize) -> PeerWrite {
        let fixture = SocketFixture::new();
        let checks = Cell::new(0);
        write_verified(&fixture.endpoint, b"fixture\n", || {
            checks.set(checks.get() + 1);
            checks.get() != failed_check
        })
        .await
    }

    #[tokio::test]
    async fn claude_relay_checks_binding_again_on_the_connected_socket_before_writing() {
        let fixture = SocketFixture::new();
        let first = Cell::new(true);
        let result = write_verified(&fixture.endpoint, b"fixture\n", || first.replace(false)).await;
        assert!(matches!(result, PeerWrite::RefusedBeforeWrite));
        let (mut receiver, _) = fixture.listener.accept().await.unwrap();
        assert_eq!(receiver.read(&mut [0; 1]).await.unwrap(), 0);
    }

    #[tokio::test]
    async fn claude_relay_refuses_changed_inode_or_peer_generation() {
        let mut fixture = SocketFixture::new();
        fixture.endpoint.inode += 1;
        assert!(matches!(
            write_verified(&fixture.endpoint, b"fixture\n", || true).await,
            PeerWrite::RefusedBeforeWrite
        ));
        fixture.endpoint.inode -= 1;
        fixture.endpoint.peer.started_at += 1;
        assert!(matches!(
            write_verified(&fixture.endpoint, b"fixture\n", || true).await,
            PeerWrite::RefusedBeforeWrite
        ));
    }

    #[tokio::test]
    async fn claude_relay_marks_socket_replaced_during_write_uncertain() {
        assert!(matches!(
            write_with_replaced_socket().await,
            PeerWrite::Uncertain
        ));
    }

    async fn write_with_replaced_socket() -> PeerWrite {
        let fixture = SocketFixture::new();
        let checks = Cell::new(0);
        let replacement = std::cell::RefCell::new(None);
        write_verified(&fixture.endpoint, b"fixture\n", || {
            replace_socket(&checks, &fixture.endpoint.path, &replacement)
        })
        .await
    }

    fn replace_socket(
        checks: &Cell<usize>,
        path: &std::path::Path,
        replacement: &std::cell::RefCell<Option<UnixListener>>,
    ) -> bool {
        checks.set(checks.get() + 1);
        if checks.get() != 3 {
            return true;
        }
        std::fs::remove_file(path).unwrap();
        *replacement.borrow_mut() = Some(UnixListener::bind(path).unwrap());
        true
    }
}
