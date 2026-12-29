//! Authenticated macOS Unix-domain socket listener for `/Library/ChecklistMachine/file-proof.sock`.
//!
//! Enforces strict privilege separation (SEC-2): workspace pinning, traversal, and
//! file/directory hashing execute ONLY in an unprivileged `checklist mac-file-proof-hash`
//! child dropped to `account = (uid, gid)` (with zero access to `attestor.pkcs8`),
//! offloaded via `spawn_blocking` and bounded to 4 concurrent connections so multi-GB
//! hashing never stalls `mac_supervisor`'s Tokio runtime.

use crate::{
    HashLimits, ProofError, current_unix_secs,
    dispatch::{
        HostIdentityExpected, finalize_wire_reply, parse_host_config, parse_host_workspaces,
        prepare_wire_request,
    },
    helper::{HelperHashRequest, spawn_unprivileged_hash},
    wire::{MAX_WIRE_FRAME_BYTES, WireError, WireSignReply},
};
use checklist_cli_host::{
    mac_machine::DIRECTORY,
    shim::supervised::{CLI_PATH, app_signer_peer, log_event, protected_path, reject_extended_acl},
};
use checklist_domain::identity::Attestor;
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
    task::{JoinHandle, JoinSet},
    time::timeout,
};

const FILE_PROOF_SOCKET: &str = "file-proof.sock";
const OWNER_WORKSPACES_FILE: &str = "owner-workspaces.json";
const MAX_CONFIG_BYTES: u64 = 64 * 1024;
const MAX_CONCURRENT_CONNECTIONS: usize = 4;
const IO_TIMEOUT: Duration = Duration::from_secs(10);
const HASH_TIMEOUT: Duration = Duration::from_secs(30);
const ACCEPT_PAUSE: Duration = Duration::from_millis(100);

pub type CredentialsFn =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = io::Result<Value>> + Send>> + Send + Sync>;

pub fn spawn_mac_file_proofs(
    origin: String,
    attestor: Attestor,
    get_credentials: CredentialsFn,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let dir = PathBuf::from(DIRECTORY);
        if let Err(error) = serve_loop(&dir, &origin, attestor, get_credentials).await {
            log_event("file proof listener stopped", &error);
        }
    })
}

async fn serve_loop(
    dir: &Path,
    expected_origin: &str,
    attestor: Attestor,
    get_credentials: CredentialsFn,
) -> io::Result<()> {
    let bytes = read_root_file(dir, "config.json")?;
    let account = parse_host_config(&bytes, expected_origin)
        .map_err(|_| io::Error::other("invalid file proof host config"))?
        .pairing_account;
    let (_socket, listener) = FileProofSocket::bind(dir, account)?;
    log_event("file proof", &"listening for signed app");
    let mut workers = JoinSet::new();
    loop {
        while workers.try_join_next().is_some() {}
        if workers.len() >= MAX_CONCURRENT_CONNECTIONS {
            let _ = workers.join_next().await;
        }
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) => {
                log_event("file proof accept failed", &error);
                tokio::time::sleep(ACCEPT_PAUSE).await;
                continue;
            }
        };
        let dir = dir.to_path_buf();
        let origin = expected_origin.to_owned();
        let attestor = attestor.clone();
        let creds = Arc::clone(&get_credentials);
        workers.spawn(serve_connection(
            stream, dir, origin, account, attestor, creds,
        ));
    }
}

async fn serve_connection(
    stream: UnixStream,
    dir: PathBuf,
    origin: String,
    account: (u32, u32),
    attestor: Attestor,
    creds: CredentialsFn,
) {
    if let Err(error) = handle_stream(stream, &dir, &origin, account, &attestor, &creds).await {
        log_event("file proof refused", &error);
    }
}

async fn handle_stream(
    stream: UnixStream,
    dir: &Path,
    expected_origin: &str,
    account: (u32, u32),
    attestor: &Attestor,
    get_credentials: &CredentialsFn,
) -> io::Result<()> {
    let peer = app_signer_peer(&stream, account)?;
    let mut reader = BufReader::new(stream);
    let frame = timeout(
        IO_TIMEOUT,
        read_line_frame(&mut reader, MAX_WIRE_FRAME_BYTES),
    )
    .await??;
    if !reader.buffer().is_empty() || app_signer_peer(reader.get_ref(), account)? != peer {
        return Err(io::Error::other("file proof peer changed"));
    }
    let reply = sign_from_host(
        dir,
        expected_origin,
        account,
        &frame,
        attestor,
        get_credentials,
    )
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
    let encoded = encode_reply_frame(reply)?;
    timeout(IO_TIMEOUT, write_all_frame(stream, &encoded)).await??;
    Ok(())
}

fn encode_reply_frame(reply: &WireSignReply) -> io::Result<Vec<u8>> {
    let mut encoded =
        serde_json::to_vec(reply).map_err(|_| io::Error::other("invalid file proof reply"))?;
    encoded.push(b'\n');
    if encoded.len() > MAX_WIRE_FRAME_BYTES + 1 {
        return Err(io::Error::other("file proof reply exceeds size limit"));
    }
    Ok(encoded)
}

async fn sign_from_host(
    dir: &Path,
    expected_origin: &str,
    account: (u32, u32),
    frame: &[u8],
    attestor: &Attestor,
    get_credentials: &CredentialsFn,
) -> Result<WireSignReply, ProofError> {
    let (config_bytes, owner_bytes) = read_workspace_configs(dir)?;
    let config = parse_host_config(&config_bytes, expected_origin)?;
    let workspaces = parse_host_workspaces(
        owner_bytes.as_deref(),
        &config_bytes,
        expected_origin,
        account,
    )?;
    let creds = get_credentials().await.map_err(|_| ProofError::Signing)?;
    let (machine_id, machine_generation) = extract_machine_identity(&creds)?;
    let expected = HostIdentityExpected {
        origin: &config.origin,
        server_id: config.server_id,
        incarnation: config.incarnation,
        machine_id,
        machine_generation,
    };
    let (target_path, req, workspace) = prepare_wire_request(frame, &expected, &workspaces)?;
    let helper_req = HelperHashRequest {
        account,
        workspace_root: workspace.workspace_path.clone(),
        root_ref: req.workspace.root_ref,
        root_fingerprint: req.workspace.root_fingerprint,
        target_path,
        kind: req.kind,
        limits: HashLimits::default(),
    };
    let hashed = run_helper_blocking(helper_req).await?;
    // Sign in the root parent with its pre-parsed attestor only after the unprivileged child exits.
    let signed = finalize_wire_reply(
        hashed,
        &req,
        &workspace.workspace_path,
        attestor,
        current_unix_secs()?,
    )?;
    Ok(WireSignReply::Ok(Box::new(signed)))
}

async fn run_helper_blocking(req: HelperHashRequest) -> Result<crate::HashedEntry, ProofError> {
    tokio::task::spawn_blocking(move || {
        spawn_unprivileged_hash(Path::new(CLI_PATH), &req, HASH_TIMEOUT)
    })
    .await
    .map_err(|_| ProofError::Signing)?
}

fn read_workspace_configs(dir: &Path) -> Result<(Vec<u8>, Option<Vec<u8>>), ProofError> {
    let config_bytes = read_root_file(dir, "config.json").map_err(|_| ProofError::RootMismatch)?;
    let owner_bytes = match read_root_file(dir, OWNER_WORKSPACES_FILE) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return Err(ProofError::RootMismatch),
    };
    Ok((config_bytes, owner_bytes))
}

fn extract_machine_identity(creds: &Value) -> Result<(&str, i64), ProofError> {
    let machine_id = creds["issuer_id"].as_str().ok_or(ProofError::Signing)?;
    let machine_generation = creds["issuer_generation"]
        .as_str()
        .and_then(|raw| raw.parse::<i64>().ok())
        .ok_or(ProofError::Signing)?;
    Ok((machine_id, machine_generation))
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
    let count = reader
        .take((limit + 1) as u64)
        .read_until(b'\n', &mut line)
        .await?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outbound_reply_frame_refuses_payload_over_wire_limit() {
        let oversized = WireSignReply::Err(WireError {
            code: "SIGNING_FAILED".into(),
            message: "x".repeat(MAX_WIRE_FRAME_BYTES),
        });
        assert!(encode_reply_frame(&oversized).is_err());

        let normal = WireSignReply::Err(WireError::from(ProofError::Expired));
        let encoded = encode_reply_frame(&normal).unwrap();
        assert!(encoded.ends_with(b"\n"));
        assert!(encoded.len() <= MAX_WIRE_FRAME_BYTES + 1);
    }
}
