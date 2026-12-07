use super::*;
use crate::transfer_edge::listener::control_length;
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Seek, Write},
    os::{
        fd::{AsRawFd, FromRawFd, RawFd},
        unix::fs::{DirBuilderExt, FileTypeExt},
    },
    path::{Path, PathBuf},
    process::Stdio,
};
use tokio::{
    io::Interest,
    net::{UnixListener, UnixStream},
    process::{Child, Command},
};

pub(super) async fn verify(fx: &Fixture, binary: &str) {
    let run_dir = PathBuf::from(env("CHECKLIST_2C_SCRATCH_DIR"));
    assert!(run_dir.is_absolute());
    let runtime = run_dir.join(format!("edge-{}", Uuid::new_v4().simple()));
    DirBuilder::new().mode(0o700).create(&runtime).unwrap();
    let control = runtime.join("edge.sock");
    verify_legacy_listener(fx, binary, &control).await;
    let mut child = spawn(fx, binary, &control);
    wait_ready(&mut child, &control).await;
    expect_busy(fx, binary, &control).await;

    let gateway = handoff_gateway(fx, &control).await;
    let pid = child.id().unwrap();
    let idle = memory(pid, "VmRSS:");
    let held = fill_native_capacity(fx, &gateway).await;
    let saturated = memory(pid, "VmRSS:");
    let peak = memory(pid, "VmHWM:");
    let spare = fx.put(&fx.issuer().await, 1_048_576, [0; 32]).await;
    let _refused = expect_capacity_refusal(fx, &gateway, &spare.grant).await;
    println!(
        "2C checklist-transfer-edge PID RSS KiB: idle={idle}, 32 admitted={saturated}, VmHWM={peak}"
    );

    child.kill().await.unwrap();
    drop(held);
    verify_restarted_edge(fx, binary, &control, &gateway, &spare.grant).await;
}

async fn verify_legacy_listener(fx: &Fixture, binary: &str, control: &Path) {
    // An edge from before the directory lock still owns a live listener.
    let legacy = UnixListener::bind(control).unwrap();
    expect_busy(fx, binary, control).await;
    UnixStream::connect(control).await.unwrap();
    drop(legacy);
}

async fn handoff_gateway(fx: &Fixture, control: &Path) -> Gateway {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let handoff_path = control.to_path_buf();
    let loader = tokio::spawn(async move {
        while let Ok((tcp, _)) = listener.accept().await {
            tokio::time::timeout(Duration::from_millis(250), handoff(tcp, &handoff_path))
                .await
                .unwrap()
                .unwrap();
        }
    });
    Gateway {
        address,
        task: loader,
        client: fx.client(address),
    }
}

async fn fill_native_capacity(fx: &Fixture, gateway: &Gateway) -> Vec<TlsStream<TcpStream>> {
    let mut held = Vec::new();
    for _ in 0..16 {
        let issuer = fx.issuer().await;
        for _ in 0..2 {
            let upload = fx.put(&issuer, 1_048_576, [0; 32]).await;
            held.push(cases::admitted_stall(fx, gateway, &upload.grant).await);
            fx.wait_admissions(held.len() as i64).await;
        }
    }
    held
}

async fn expect_capacity_refusal(
    fx: &Fixture,
    gateway: &Gateway,
    grant: &SignedTransfer,
) -> TlsStream<TcpStream> {
    let mut wire = cases::stall(fx, gateway, grant).await;
    assert_eq!(status(&mut wire).await, 429);
    assert_eq!(fx.admissions(Some(id(grant)), false).await, 0);
    wire
}

async fn verify_restarted_edge(
    fx: &Fixture,
    binary: &str,
    control: &Path,
    gateway: &Gateway,
    spare: &SignedTransfer,
) {
    assert!(
        fs::symlink_metadata(control)
            .unwrap()
            .file_type()
            .is_socket()
    );
    assert_eq!(
        UnixStream::connect(control).await.unwrap_err().kind(),
        io::ErrorKind::ConnectionRefused,
    );
    // The same handoff listener and control path must recover after SIGKILL.
    let mut restarted = spawn(fx, binary, control);
    wait_ready(&mut restarted, control).await;
    let mut after_restart = cases::stall(fx, gateway, spare).await;
    assert_eq!(status(&mut after_restart).await, 429);
    assert_eq!(fx.admissions(None, true).await, 32);
    assert_eq!(fx.admissions(Some(id(spare)), false).await, 0);
    restarted.kill().await.unwrap();
    println!(
        "2C live listeners preserved with and without a directory lock; same control path recovered after SIGKILL; 32 admissions retained and spare refused with 429"
    );
}

fn spawn(fx: &Fixture, binary: &str, path: &Path) -> Child {
    let database = inherited_file(fx.url.as_bytes());
    let cert = inherited_file(fx.cert_pem.as_bytes());
    let key = inherited_file(fx.fixture_key_pem.as_bytes());
    // SAFETY: the operating-system UID has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let child = Command::new(binary)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .env("CHECKLIST_EDGE_SERVER_ID", fx.server_id.to_string())
        .env("CHECKLIST_EDGE_INCARNATION", fx.incarnation.to_string())
        .env("CHECKLIST_EDGE_DATABASE_URL_FILE", fd_path(&database))
        .env("CHECKLIST_EDGE_TLS_CERT_FILE", fd_path(&cert))
        .env("CHECKLIST_EDGE_TLS_KEY_FILE", fd_path(&key))
        .env("CHECKLIST_EDGE_GARAGE_ADDR", fx.garage.to_string())
        .env("CHECKLIST_EDGE_ORIGIN", ORIGIN)
        .env("CHECKLIST_EDGE_MANAGED_BUCKET", MANAGED)
        .env("CHECKLIST_EDGE_EXPORT_BUCKET", EXPORTS)
        .env("CHECKLIST_EDGE_CADDY_SOCKET", path)
        .env("CHECKLIST_EDGE_CADDY_UID", uid.to_string())
        .spawn()
        .expect("start dedicated edge");
    // Anonymous, inherited descriptors keep the generated fixture key off disk.
    drop((database, cert, key));
    child
}

async fn expect_busy(fx: &Fixture, binary: &str, path: &Path) {
    let mut child = spawn(fx, binary, path);
    let exit = tokio::time::timeout(Duration::from_secs(3), child.wait())
        .await
        .expect("second edge must refuse the occupied path")
        .unwrap();
    assert_eq!(exit.code(), Some(1));
}

async fn wait_ready(child: &mut Child, path: &Path) {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        assert!(
            child.try_wait().unwrap().is_none() && Instant::now() < deadline,
            "dedicated edge startup"
        );
        if UnixStream::connect(path).await.is_ok() {
            return;
        }
        sleep(Duration::from_millis(15)).await;
    }
}

fn inherited_file(data: &[u8]) -> File {
    // SAFETY: the C string is static. The returned fd is uniquely owned on success.
    let fd = unsafe { libc::memfd_create(c"2c-public-fixture".as_ptr(), 0) };
    assert!(fd >= 0);
    // SAFETY: memfd_create returned a valid new fd. The child inherits a separate reference.
    let mut file = unsafe { File::from_raw_fd(fd) };
    file.write_all(data).unwrap();
    file.rewind().unwrap();
    file
}

fn fd_path(file: &File) -> String {
    format!("/proc/self/fd/{}", file.as_raw_fd())
}

fn memory(pid: u32, metric: &str) -> u64 {
    let data = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    data.lines()
        .find_map(|line| line.strip_prefix(metric))
        .unwrap()
        .split_whitespace()
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

async fn handoff(socket: TcpStream, path: &Path) -> io::Result<()> {
    let control = UnixStream::connect(path).await?;
    loop {
        control.writable().await?;
        match control.try_io(Interest::WRITABLE, || {
            send_descriptors(&control, 1, &[socket.as_raw_fd()])
        }) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
            result => return result,
        }
    }
}

fn send_descriptors(control: &UnixStream, mark: u8, descriptors: &[RawFd]) -> io::Result<()> {
    let mut marker = [mark];
    let mut payload = libc::iovec {
        iov_base: marker.as_mut_ptr().cast(),
        iov_len: 1,
    };
    let mut ancillary = [0usize; 32];
    let descriptor_bytes = std::mem::size_of_val(descriptors);
    let capacity = std::mem::size_of_val(&ancillary);
    if descriptor_bytes == 0 || descriptor_bytes > capacity {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let width: libc::c_uint = control_length(descriptor_bytes)?;
    // SAFETY: the buffers remain live and aligned through sendmsg. The
    // descriptors are borrowed while the kernel takes references.
    let n = unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut payload;
        message.msg_iovlen = 1;
        message.msg_control = ancillary.as_mut_ptr().cast();
        let space = libc::CMSG_SPACE(width);
        let bytes: usize = control_length(space)?;
        if bytes > capacity {
            return Err(io::ErrorKind::InvalidData.into());
        }
        message.msg_controllen = control_length(space)?;
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = control_length(libc::CMSG_LEN(width))?;
        libc::CMSG_DATA(header)
            .cast::<RawFd>()
            .copy_from_nonoverlapping(descriptors.as_ptr(), descriptors.len());
        libc::sendmsg(
            control.as_raw_fd(),
            &message,
            libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
        )
    };
    if n == 1 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[tokio::test]
async fn native_control_accepts_one_tcp_descriptor() {
    assert_received_tcp("127.0.0.1:0").await;
    assert_received_tcp("[::1]:0").await;
}

async fn assert_received_tcp(address: &str) {
    let (socket, mut peer) = descriptor_fixture(address, 1, 1).await;
    let mut socket = socket.unwrap();
    peer.write_all(b"ok").await.unwrap();
    let mut data = [0; 2];
    tokio::time::timeout(Duration::from_secs(2), socket.read_exact(&mut data))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(&data, b"ok");
}

#[tokio::test]
async fn native_control_refuses_invalid_handoffs_and_closes_received_descriptors() {
    for (mark, count) in [(0, 1), (1, 0), (1, 2), (1, 32)] {
        let (socket, mut peer) = descriptor_fixture("127.0.0.1:0", mark, count).await;
        assert!(
            matches!(socket, Err(super::super::Error::BadRequest)),
            "{mark}, {count}"
        );
        let mut byte = [0; 1];
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(2), peer.read(&mut byte))
                .await
                .expect("refused handoff left a descriptor open")
                .unwrap(),
            0,
        );
    }
}

#[tokio::test]
async fn native_control_refuses_other_socket_types_and_closes_received_descriptors() {
    let udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let udp_peer = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    udp.connect(udp_peer.local_addr().unwrap()).unwrap();
    assert_refused_descriptor(udp).await;

    let (unix, _unix_peer) = UnixStream::pair().unwrap();
    assert_refused_descriptor(unix).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    assert_refused_descriptor(listener).await;

    let (reader, writer) = io::pipe().unwrap();
    drop(writer);
    assert_refused_descriptor(reader).await;
}

async fn assert_refused_descriptor(socket: impl AsRawFd) {
    let inode = fs::read_link(format!("/proc/self/fd/{}", socket.as_raw_fd())).unwrap();
    let (sender, receiver) = UnixStream::pair().unwrap();
    send_descriptors(&sender, 1, &[socket.as_raw_fd()]).unwrap();
    drop(socket);
    assert!(matches!(
        adopt_descriptor(receiver).await,
        Err(super::super::Error::BadRequest)
    ));
    assert!(
        !fs::read_dir("/proc/self/fd")
            .unwrap()
            .flatten()
            .any(|entry| fs::read_link(entry.path()).is_ok_and(|target| target == inode)),
        "refused handoff left a descriptor open",
    );
}

async fn descriptor_fixture(
    address: &str,
    mark: u8,
    count: usize,
) -> (Result<TcpStream, super::super::Error>, TcpStream) {
    let listener = TcpListener::bind(address).await.unwrap();
    let peer = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let (socket, _) = listener.accept().await.unwrap();
    let (mut sender, receiver) = UnixStream::pair().unwrap();
    if count == 0 {
        sender.write_all(&[mark]).await.unwrap();
    } else {
        send_descriptors(&sender, mark, &vec![socket.as_raw_fd(); count]).unwrap();
    }
    drop(socket);
    (adopt_descriptor(receiver).await, peer)
}

async fn adopt_descriptor(receiver: UnixStream) -> Result<TcpStream, super::super::Error> {
    let uid = receiver.peer_cred().unwrap().uid();
    tokio::time::timeout(
        Duration::from_secs(2),
        crate::transfer_edge::accept_caddy_socket(receiver, uid),
    )
    .await
    .unwrap()
}
