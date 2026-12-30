//! Dedicated Checklist object origin. Caddy hands off the raw accepted socket
//! before TLS or HTTP. This process owns the bounded TLS and Garage handoffs.

#[cfg(target_os = "linux")]
use {
    crate::{
        backend::BucketNames,
        transfer_edge::{Authority, Edge, Error, accept_caddy_socket},
    },
    rustls::{
        ServerConfig,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject},
    },
    std::{
        env, fs, io,
        os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        path::Path,
        sync::Arc,
        time::Duration,
    },
    tokio::{
        net::{TcpListener, TcpStream, UnixListener, UnixStream},
        sync::Semaphore,
    },
};

#[cfg(target_os = "linux")]
const HANDOFF_CONNECTIONS: usize = 40;
#[cfg(target_os = "linux")]
const HANDOFF_TIMEOUT: Duration = Duration::from_millis(250);
#[cfg(target_os = "linux")]
const ACCEPT_BACKOFF_MIN: Duration = Duration::from_millis(10);
#[cfg(target_os = "linux")]
const ACCEPT_BACKOFF_MAX: Duration = Duration::from_millis(250);

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AcceptFailure {
    RetryNow,
    Backoff,
    Fatal,
}

#[cfg(target_os = "linux")]
#[tokio::main(worker_threads = 2)]
pub async fn run_process() -> std::process::ExitCode {
    let _ = rustls::crypto::ring::default_provider().install_default();
    if let Err(error) = run().await {
        eprintln!("Checklist transfer edge: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

#[cfg(not(target_os = "linux"))]
pub fn run_process() -> std::process::ExitCode {
    eprintln!("Checklist transfer edge requires Linux socket queue controls");
    std::process::ExitCode::FAILURE
}

#[cfg(target_os = "linux")]
async fn run() -> Result<(), Error> {
    crate::transfer_edge::metrics::init_subscriber();
    let secret_file = setting("CHECKLIST_EDGE_DATABASE_URL_FILE")?;
    let database_url = fs::read_to_string(secret_file).map_err(|_| Error::Unavailable)?;
    let db_ca = env::var_os("CHECKLIST_EDGE_DATABASE_CA_FILE")
        .map(fs::read)
        .transpose()
        .map_err(|_| Error::Unavailable)?;
    let incarnation = setting("CHECKLIST_EDGE_INCARNATION")?
        .parse()
        .map_err(|_| Error::Unavailable)?;
    let server_id = setting("CHECKLIST_EDGE_SERVER_ID")?
        .parse()
        .map_err(|_| Error::Unavailable)?;
    let authority = Authority::connect(
        database_url.trim(),
        server_id,
        incarnation,
        db_ca.as_deref(),
    )
    .await?;
    let garage = setting("CHECKLIST_EDGE_GARAGE_ADDR")?
        .parse()
        .map_err(|_| Error::Unavailable)?;
    let buckets = BucketNames::new(
        &setting("CHECKLIST_EDGE_MANAGED_BUCKET")?,
        &setting("CHECKLIST_EDGE_EXPORT_BUCKET")?,
    )
    .map_err(|_| Error::Unavailable)?;
    let origin = setting("CHECKLIST_EDGE_ORIGIN")?;
    let tls = server_tls()?;
    let edge = build_edge_with_metrics(authority, garage, &origin, buckets, tls).await?;

    let path = setting("CHECKLIST_EDGE_CADDY_SOCKET")?;
    let caddy_uid = setting("CHECKLIST_EDGE_CADDY_UID")?
        .parse()
        .map_err(|_| Error::Unavailable)?;
    let (listener, _runtime_lock) = bind_control(Path::new(&path))
        .await
        .map_err(|_| Error::Unavailable)?;
    let handoffs = Arc::new(Semaphore::new(HANDOFF_CONNECTIONS));
    serve_control(
        || async { listener.accept().await.map(|(control, _)| control) },
        caddy_uid,
        handoffs,
        move |socket| edge.accept(socket),
    )
    .await
}

#[cfg(target_os = "linux")]
async fn serve_control<F, Fut, S>(
    mut accept_next: F,
    caddy_uid: u32,
    handoffs: Arc<Semaphore>,
    on_socket: S,
) -> Result<(), Error>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = io::Result<UnixStream>>,
    S: Fn(TcpStream) + Clone + Send + 'static,
{
    let mut backoff = ACCEPT_BACKOFF_MIN;
    loop {
        match accept_next().await {
            Ok(control) => {
                backoff = ACCEPT_BACKOFF_MIN;
                spawn_handoff(control, caddy_uid, &handoffs, on_socket.clone());
            }
            Err(error) => {
                handle_accept_error(&error, &mut backoff).await?;
            }
        }
    }
}

#[cfg(target_os = "linux")]
async fn handle_accept_error(error: &io::Error, backoff: &mut Duration) -> Result<(), Error> {
    match classify_accept_error(error) {
        AcceptFailure::RetryNow => Ok(()),
        AcceptFailure::Backoff => {
            eprintln!("Checklist transfer edge: control accept error: {error}");
            tokio::time::sleep(*backoff).await;
            *backoff = next_accept_backoff(*backoff);
            Ok(())
        }
        AcceptFailure::Fatal => {
            eprintln!("Checklist transfer edge: fatal control accept error: {error}");
            Err(Error::Unavailable)
        }
    }
}

#[cfg(target_os = "linux")]
fn classify_accept_error(error: &io::Error) -> AcceptFailure {
    match error.kind() {
        io::ErrorKind::ConnectionAborted
        | io::ErrorKind::ConnectionReset
        | io::ErrorKind::Interrupted
        | io::ErrorKind::WouldBlock => AcceptFailure::RetryNow,
        _ => match error.raw_os_error() {
            Some(libc::EBADF | libc::EINVAL | libc::ENOTSOCK | libc::EOPNOTSUPP) => {
                AcceptFailure::Fatal
            }
            _ => AcceptFailure::Backoff,
        },
    }
}

#[cfg(target_os = "linux")]
fn next_accept_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(ACCEPT_BACKOFF_MAX)
}

#[cfg(target_os = "linux")]
fn spawn_handoff<S>(control: UnixStream, caddy_uid: u32, handoffs: &Arc<Semaphore>, on_socket: S)
where
    S: Fn(TcpStream) + Send + 'static,
{
    let Ok(permit) = handoffs.clone().try_acquire_owned() else {
        return;
    };
    tokio::spawn(async move {
        let _permit = permit;
        if let Ok(Ok(socket)) =
            tokio::time::timeout(HANDOFF_TIMEOUT, accept_caddy_socket(control, caddy_uid)).await
        {
            on_socket(socket);
        }
    });
}

#[cfg(target_os = "linux")]
fn setting(name: &str) -> Result<String, Error> {
    env::var(name).map_err(|_| Error::Unavailable)
}

#[cfg(target_os = "linux")]
async fn build_edge_with_metrics(
    authority: Authority,
    garage: std::net::SocketAddr,
    origin: &str,
    buckets: BucketNames,
    tls: ServerConfig,
) -> Result<Arc<Edge>, Error> {
    let edge = Arc::new(Edge::new(authority, garage, origin, buckets, tls)?);
    if let Some(op_addr) = operator_listen_addr()? {
        let op_listener = TcpListener::bind(op_addr)
            .await
            .map_err(|_| Error::Unavailable)?;
        tokio::spawn(crate::transfer_edge::metrics::serve_operator_metrics(
            op_listener,
            edge.metrics(),
        ));
    }
    Ok(edge)
}

#[cfg(target_os = "linux")]
fn operator_listen_addr() -> Result<Option<std::net::SocketAddr>, Error> {
    let Some(raw) = env::var_os("CHECKLIST_EDGE_OPERATOR_LISTEN_ADDR") else {
        return Ok(None);
    };
    let text = raw.to_str().ok_or(Error::Unavailable)?;
    parse_operator_listen_addr(text)
}

#[cfg(target_os = "linux")]
fn parse_operator_listen_addr(raw: &str) -> Result<Option<std::net::SocketAddr>, Error> {
    let text = raw.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let addr: std::net::SocketAddr = text.parse().map_err(|_| Error::Unavailable)?;
    if !addr.ip().is_loopback() {
        return Err(Error::Unavailable);
    }
    Ok(Some(addr))
}

#[cfg(target_os = "linux")]
fn server_tls() -> Result<ServerConfig, Error> {
    let certs = CertificateDer::pem_file_iter(setting("CHECKLIST_EDGE_TLS_CERT_FILE")?)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|_| Error::Unavailable)?;
    let key = PrivateKeyDer::from_pem_file(setting("CHECKLIST_EDGE_TLS_KEY_FILE")?)
        .map_err(|_| Error::Unavailable)?;
    ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|_| Error::Unavailable)?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|_| Error::Unavailable)
}

#[cfg(target_os = "linux")]
async fn bind_control(path: &Path) -> io::Result<(UnixListener, fs::File)> {
    let parent = path
        .parent()
        .filter(|parent| parent.is_absolute())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let runtime = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(parent)?;
    // SAFETY: reading the effective UID requires no preconditions.
    let uid = unsafe { libc::geteuid() };
    let metadata = runtime.metadata()?;
    if metadata.uid() != uid || metadata.mode() & 0o027 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    // The kernel releases this lock at process death. Every edge holds it
    // from before bind until it stops serving; Caddy only connects.
    runtime.try_lock().map_err(io::Error::from)?;
    match fs::symlink_metadata(path) {
        Ok(entry) if entry.file_type().is_socket() && entry.uid() == uid => {
            // Also preserve a listener started by a version without the lock.
            // A full backlog, a live listener or an unclear result fails closed.
            match tokio::time::timeout(Duration::from_millis(250), UnixStream::connect(path)).await
            {
                Ok(Err(error)) if error.kind() == io::ErrorKind::ConnectionRefused => {
                    fs::remove_file(path)?;
                }
                _ => return Err(io::ErrorKind::AddrInUse.into()),
            }
        }
        Ok(_) => return Err(io::ErrorKind::AddrInUse.into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o660))?;
    Ok((listener, runtime))
}

#[cfg(all(test, target_os = "linux"))]
#[path = "entry_tests.rs"]
mod tests;
