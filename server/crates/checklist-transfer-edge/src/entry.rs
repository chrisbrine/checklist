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
    tokio::net::{UnixListener, UnixStream},
};

#[cfg(target_os = "linux")]
#[tokio::main(worker_threads = 2)]
pub async fn run_process() -> std::process::ExitCode {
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
    let edge = Arc::new(Edge::new(authority, garage, &origin, buckets, tls)?);

    let path = setting("CHECKLIST_EDGE_CADDY_SOCKET")?;
    let caddy_uid = setting("CHECKLIST_EDGE_CADDY_UID")?
        .parse()
        .map_err(|_| Error::Unavailable)?;
    let (listener, _runtime_lock) = bind_control(Path::new(&path))
        .await
        .map_err(|_| Error::Unavailable)?;
    loop {
        let (control, _) = listener.accept().await.map_err(|_| Error::Unavailable)?;
        if let Ok(Ok(socket)) = tokio::time::timeout(
            Duration::from_millis(250),
            accept_caddy_socket(control, caddy_uid),
        )
        .await
        {
            edge.accept(socket);
        }
    }
}

#[cfg(target_os = "linux")]
fn setting(name: &str) -> Result<String, Error> {
    env::var(name).map_err(|_| Error::Unavailable)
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
