//! Authenticated macOS Unix-domain socket listener for `/Library/ChecklistMachine/file-proof.sock`.

use crate::{
    EnrolledWorkspace, HashLimits, HostProofContext, ProofError, current_unix_secs,
    handle_wire_frame,
    wire::{MAX_WIRE_FRAME_BYTES, WireError, WireSignReply},
};
use checklist_cli_host::{
    mac_machine::DIRECTORY,
    shim::supervised::{app_signer_peer, log_event, protected_path, reject_extended_acl},
};
use checklist_domain::identity::{Attestor, Digest};
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    future::Future,
    io::{self, Read},
    os::{
        fd::AsFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt, chown},
    },
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{UnixListener, UnixStream},
    task::JoinHandle,
    time::timeout,
};
use uuid::Uuid;

const FILE_PROOF_SOCKET: &str = "file-proof.sock";
const OWNER_WORKSPACES_FILE: &str = "owner-workspaces.json";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

pub type CredentialsFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = io::Result<Value>> + Send>> + Send + Sync>;

pub fn spawn_mac_file_proofs(
    origin: String,
    get_credentials: CredentialsFn,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let dir = PathBuf::from(DIRECTORY);
        if let Err(error) = serve_loop(&dir, &origin, &get_credentials).await {
            log_event("file proof listener stopped", &error);
        }
    })
}

async fn serve_loop(
    dir: &Path,
    expected_origin: &str,
    get_credentials: &CredentialsFn,
) -> io::Result<()> {
    let config = load_host_config(dir, expected_origin)?;
    let account = config.pairing_account()?;
    let (_socket, listener) = FileProofSocket::bind(dir, account)?;
    log_event("file proof", &"listening for signed app");
    loop {
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                log_event("file proof accept failed", &error);
                tokio::time::sleep(ACCEPT_PAUSE).await;
                continue;
            }
        };
        if let Err(error) = handle_stream(stream, dir, expected_origin, account, get_credentials).await {
            log_event("file proof refused", &error);
        }
    }
}

async fn handle_stream(
    stream: UnixStream,
    dir: &Path,
    expected_origin: &str,
    account: (u32, u32),
    get_credentials: &CredentialsFn,
) -> io::Result<()> {
    let peer = app_signer_peer(&stream, account)?;
    let mut reader = BufReader::new(stream);
    let frame = timeout(IO_TIMEOUT, read_line_frame(&mut reader, MAX_WIRE_FRAME_BYTES)).await??;
    if !reader.buffer().is_empty() || app_signer_peer(reader.get_ref(), account)? != peer {
        return Err(io::Error::other("file proof peer changed"));
    }
    let reply = sign_from_host(dir, expected_origin, account, &frame, get_credentials)
        .await
        .unwrap_or_else(|error| WireSignReply::Err(WireError::from(error)));
    let mut stream = reader.into_inner();
    if app_signer_peer(&stream, account)? != peer {
        return Err(io::Error::other("file proof peer changed before reply"));
    }
    send_reply_frame(&mut stream, &reply).await
}

async fn send_reply_frame(stream: &mut UnixStream, reply: &WireSignReply) -> io::Result<()> {
    if let WireSignReply::Err(err) = reply {
        log_event("file proof denied", &err.code);
    }
    let mut encoded = serde_json::to_vec(reply)
        .map_err(|_| io::Error::other("invalid file proof reply"))?;
    encoded.push(b'\n');
    timeout(IO_TIMEOUT, write_all_frame(stream, &encoded)).await??;
    Ok(())
}

async fn sign_from_host(
    dir: &Path,
    expected_origin: &str,
    account: (u32, u32),
    frame: &[u8],
    get_credentials: &CredentialsFn,
) -> Result<WireSignReply, ProofError> {
    let config = load_host_config(dir, expected_origin).map_err(|_| ProofError::RootMismatch)?;
    let creds = get_credentials().await.map_err(|_| ProofError::Signing)?;
    let machine_id = creds["issuer_id"].as_str().ok_or(ProofError::Signing)?;
    let machine_generation = creds["issuer_generation"]
        .as_str()
        .and_then(|raw| raw.parse::<i64>().ok())
        .ok_or(ProofError::Signing)?;
    let key_bytes = read_root_file(dir, "attestor.pkcs8").map_err(|_| ProofError::Signing)?;
    let attestor = Attestor::from_pkcs8(&key_bytes).map_err(|_| ProofError::Signing)?;
    let workspaces = load_enrolled_workspaces(dir, &config, account)?;
    let ctx = HostProofContext {
        origin: &config.origin,
        server_id: config.installation.server_id,
        incarnation: config.installation.incarnation,
        machine_id,
        machine_generation,
        attestor: &attestor,
        workspaces: &workspaces,
        now_secs: current_unix_secs()?,
        limits: HashLimits::default(),
    };
    Ok(handle_wire_frame(frame, &ctx))
}

#[derive(Deserialize)]
struct HostInstallation {
    server_id: Uuid,
    incarnation: Uuid,
}

#[derive(Deserialize)]
struct HostConfigView {
    origin: String,
    installation: HostInstallation,
    project_id: Option<String>,
    #[serde(default)]
    grants: Vec<HostGrantView>,
}

#[derive(Deserialize)]
struct HostGrantView {
    uid: u32,
    gid: u32,
    workspace_path: PathBuf,
    root_ref: String,
    root_fingerprint: Digest,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnerWorkspaceEntry {
    uid: u32,
    gid: u32,
    project_id: String,
    workspace_path: PathBuf,
    root_ref: Uuid,
    root_fingerprint: Digest,
}

impl HostConfigView {
    fn pairing_account(&self) -> io::Result<(u32, u32)> {
        let first = self
            .grants
            .first()
            .map(|g| (g.uid, g.gid))
            .filter(|&(uid, gid)| uid != 0 && gid != 0)
            .ok_or_else(|| io::Error::other("file proof listener needs installing account"))?;
        if self.grants.iter().all(|g| (g.uid, g.gid) == first) {
            Ok(first)
        } else {
            Err(io::Error::other("inconsistent Mac grant accounts"))
        }
    }
}

fn load_host_config(dir: &Path, expected_origin: &str) -> io::Result<HostConfigView> {
    let bytes = read_root_file(dir, "config.json")?;
    let parsed: HostConfigView =
        serde_json::from_slice(&bytes).map_err(|_| io::Error::other("invalid host config"))?;
    if parsed.origin != expected_origin
        || parsed.installation.server_id.is_nil()
        || parsed.installation.incarnation.is_nil()
    {
        return Err(io::Error::other("host config origin or installation mismatch"));
    }
    Ok(parsed)
}

fn load_enrolled_workspaces(
    dir: &Path,
    config: &HostConfigView,
    account: (u32, u32),
) -> Result<Vec<EnrolledWorkspace>, ProofError> {
    let mut result = Vec::new();
    match read_root_file(dir, OWNER_WORKSPACES_FILE) {
        Ok(bytes) => {
            let entries: Vec<OwnerWorkspaceEntry> =
                serde_json::from_slice(&bytes).map_err(|_| ProofError::RootMismatch)?;
            for entry in entries.into_iter().filter(|e| (e.uid, e.gid) == account) {
                result.push(EnrolledWorkspace {
                    project_id: Some(entry.project_id),
                    workspace_path: entry.workspace_path,
                    root_ref: entry.root_ref,
                    root_fingerprint: entry.root_fingerprint,
                });
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return Err(ProofError::RootMismatch),
    }
    for grant in config.grants.iter().filter(|g| (g.uid, g.gid) == account) {
        if let Ok(root_ref) = Uuid::parse_str(&grant.root_ref) {
            result.push(EnrolledWorkspace {
                project_id: config.project_id.clone(),
                workspace_path: grant.workspace_path.clone(),
                root_ref,
                root_fingerprint: grant.root_fingerprint,
            });
        }
    }
    Ok(result)
}

fn read_root_file(dir: &Path, name: &str) -> io::Result<Vec<u8>> {
    protected_path(dir, true)?;
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(name))?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != 0 || (meta.mode() & 0o077) != 0 || meta.nlink() != 1 {
        return Err(io::Error::other("unprotected root supervisor file"));
    }
    reject_extended_acl(file.as_fd())?;
    let mut data = Vec::new();
    file.take(MAX_CONFIG_BYTES + 1).read_to_end(&mut data)?;
    if data.len() as u64 > MAX_CONFIG_BYTES {
        return Err(io::Error::other("supervisor file exceeds limit"));
    }
    Ok(data)
}

async fn read_line_frame(reader: &mut BufReader<UnixStream>, limit: usize) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let count = reader.take((limit + 1) as u64).read_until(b'\n', &mut line).await?;
    if count == 0 || !line.ends_with(b"\n") {
        return Err(io::Error::other("missing or oversized file proof frame"));
    }
    line.pop();
    if line.is_empty() || line.len() > limit {
        return Err(io::Error::other("invalid file proof frame size"));
    }
    Ok(line)
}

async fn write_all_frame(stream: &mut UnixStream, bytes: &[u8]) -> io::Result<()> {
    stream.write_all(bytes).await?;
    stream.flush().await
}

struct FileProofSocket(PathBuf);

impl FileProofSocket {
    fn bind(root: &Path, (uid, gid): (u32, u32)) -> io::Result<(Self, UnixListener)> {
        let path = root.join(FILE_PROOF_SOCKET);
        match fs::symlink_metadata(&path) {
            Ok(info) if info.file_type().is_socket() && [0, uid].contains(&info.uid()) => {
                fs::remove_file(&path)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(io::Error::other("unexpected Mac file proof socket path")),
        }
        let listener = UnixListener::bind(&path)?;
        let owned = Self(path);
        fs::set_permissions(&owned.0, fs::Permissions::from_mode(0o600))?;
        chown(&owned.0, Some(uid), Some(gid))?;
        Ok((owned, listener))
    }
}

impl Drop for FileProofSocket {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}
