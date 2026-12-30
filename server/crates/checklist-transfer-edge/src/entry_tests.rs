use super::*;
use std::{
    collections::VecDeque,
    os::fd::{AsRawFd, RawFd},
    sync::Mutex,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt, Interest},
    net::TcpListener,
    sync::mpsc,
};

#[test]
fn accept_error_classification_and_backoff_are_bounded() {
    for kind in [
        io::ErrorKind::ConnectionAborted,
        io::ErrorKind::ConnectionReset,
        io::ErrorKind::Interrupted,
        io::ErrorKind::WouldBlock,
    ] {
        assert_eq!(
            classify_accept_error(&io::Error::from(kind)),
            AcceptFailure::RetryNow
        );
    }
    for code in [libc::EMFILE, libc::ENFILE, libc::ENOBUFS, libc::ENOMEM] {
        assert_eq!(
            classify_accept_error(&io::Error::from_raw_os_error(code)),
            AcceptFailure::Backoff
        );
    }
    for code in [libc::EBADF, libc::EINVAL, libc::ENOTSOCK, libc::EOPNOTSUPP] {
        assert_eq!(
            classify_accept_error(&io::Error::from_raw_os_error(code)),
            AcceptFailure::Fatal
        );
    }
    let mut backoff = ACCEPT_BACKOFF_MIN;
    let mut seq = Vec::new();
    for _ in 0..8 {
        seq.push(backoff);
        backoff = next_accept_backoff(backoff);
    }
    assert_eq!(seq[0], Duration::from_millis(10));
    assert_eq!(*seq.last().unwrap(), ACCEPT_BACKOFF_MAX);
}

#[test]
fn operator_listen_addr_parser_enforces_loopback() {
    assert_eq!(parse_operator_listen_addr("").unwrap(), None);
    assert_eq!(
        parse_operator_listen_addr("127.0.0.1:9103").unwrap(),
        Some("127.0.0.1:9103".parse().unwrap())
    );
    assert_eq!(
        parse_operator_listen_addr("0.0.0.0:9103"),
        Err(Error::Unavailable)
    );
    assert_eq!(
        parse_operator_listen_addr("10.0.0.5:9103"),
        Err(Error::Unavailable)
    );
}

#[tokio::test]
async fn serve_control_recovers_from_transient_accept_errors_and_exits_on_fatal() {
    let (sender, receiver) = UnixStream::pair().unwrap();
    let (tcp, mut peer) = tcp_pair().await;
    send_tcp_fd(&sender, tcp.as_raw_fd()).await;
    drop((tcp, sender));

    let events = Arc::new(Mutex::new(VecDeque::from([
        Err(io::Error::from(io::ErrorKind::ConnectionAborted)),
        Err(io::Error::from_raw_os_error(libc::EMFILE)),
        Ok(receiver),
        Err(io::Error::from_raw_os_error(libc::EBADF)),
    ])));
    let (tx, mut rx) = mpsc::unbounded_channel();
    let uid = unsafe { libc::geteuid() };
    let result = serve_control(
        || std::future::ready(events.lock().unwrap().pop_front().unwrap()),
        uid,
        Arc::new(Semaphore::new(4)),
        move |socket| {
            let _ = tx.send(socket);
        },
    )
    .await;
    assert_eq!(result, Err(Error::Unavailable));
    let mut adopted = tokio::time::timeout(Duration::from_secs(2), rx.recv())
        .await
        .expect("handoff timed out")
        .expect("handoff socket missing");
    peer.write_all(b"ok").await.unwrap();
    let mut buf = [0u8; 2];
    adopted.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ok");
}

#[tokio::test]
async fn serve_control_offloads_handoff_without_head_of_line_blocking_and_bounds_concurrency() {
    let dir = std::env::temp_dir().join(format!("edge-entry-test-{}", uuid::Uuid::new_v4()));
    fs::create_dir_all(&dir).unwrap();
    let sock_path = dir.join("edge.sock");
    let listener = UnixListener::bind(&sock_path).unwrap();
    let uid = unsafe { libc::geteuid() };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let handoffs = Arc::new(Semaphore::new(2));
    let task = spawn_listener_control(listener, uid, handoffs.clone(), tx);

    // Hold a stalled control client that never sends SCM_RIGHTS.
    let _stalled = UnixStream::connect(&sock_path).await.unwrap();
    let (tcp, mut peer) = tcp_pair().await;
    let valid_ctl = UnixStream::connect(&sock_path).await.unwrap();
    send_tcp_fd(&valid_ctl, tcp.as_raw_fd()).await;
    drop(tcp);

    // The second client must complete immediately, not wait 250 ms behind `_stalled`.
    let mut adopted = tokio::time::timeout(Duration::from_millis(150), rx.recv())
        .await
        .expect("valid handoff was head-of-line blocked")
        .expect("handoff socket missing");
    peer.write_all(b"hi").await.unwrap();
    let mut buf = [0u8; 2];
    adopted.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"hi");

    // Exhaust the 2-permit semaphore with two stalled clients; a 3rd client is dropped immediately.
    let _stall1 = UnixStream::connect(&sock_path).await.unwrap();
    let _stall2 = UnixStream::connect(&sock_path).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    let _dropped = UnixStream::connect(&sock_path).await.unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(handoffs.available_permits(), 0);

    task.abort();
    let _ = fs::remove_file(&sock_path);
    let _ = fs::remove_dir(&dir);
}

fn spawn_listener_control(
    listener: UnixListener,
    uid: u32,
    handoffs: Arc<Semaphore>,
    tx: mpsc::UnboundedSender<TcpStream>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_listener_control(listener, uid, handoffs, tx))
}

async fn run_listener_control(
    listener: UnixListener,
    uid: u32,
    handoffs: Arc<Semaphore>,
    tx: mpsc::UnboundedSender<TcpStream>,
) {
    let _ = serve_control(
        || accept_unix(&listener),
        uid,
        handoffs,
        move |socket| {
            let _ = tx.send(socket);
        },
    )
    .await;
}

async fn accept_unix(listener: &UnixListener) -> io::Result<UnixStream> {
    listener.accept().await.map(|(stream, _)| stream)
}

async fn tcp_pair() -> (TcpStream, TcpStream) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (server, _) = listener.accept().await.unwrap();
    (server, client)
}

async fn send_tcp_fd(control: &UnixStream, fd: RawFd) {
    loop {
        control.writable().await.unwrap();
        match control.try_io(Interest::WRITABLE, || send_one_fd(control, fd)) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            result => {
                result.unwrap();
                return;
            }
        }
    }
}

fn send_one_fd(control: &UnixStream, fd: RawFd) -> io::Result<()> {
    let mut marker = [1u8];
    let mut payload = libc::iovec {
        iov_base: marker.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut ancillary = [0usize; 8];
    let width = libc::c_uint::try_from(std::mem::size_of::<RawFd>())
        .map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
    // SAFETY: buffers live for the duration of sendmsg and fd is open.
    let n = unsafe {
        let mut msg: libc::msghdr = std::mem::zeroed();
        msg.msg_iov = &mut payload;
        msg.msg_iovlen = 1;
        msg.msg_control = ancillary.as_mut_ptr().cast();
        msg.msg_controllen = libc::CMSG_SPACE(width) as _;
        let hdr = libc::CMSG_FIRSTHDR(&msg);
        (*hdr).cmsg_level = libc::SOL_SOCKET;
        (*hdr).cmsg_type = libc::SCM_RIGHTS;
        (*hdr).cmsg_len = libc::CMSG_LEN(width) as _;
        libc::CMSG_DATA(hdr).cast::<RawFd>().write(fd);
        libc::sendmsg(
            control.as_raw_fd(),
            &msg,
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        )
    };
    if n == 1 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}
