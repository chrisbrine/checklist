mod client;

pub use client::run_browser_admin_client;

use checklist_domain::{identity::Origin, json_input::decode};
use checklist_store_runtime::identity::{
    BrowserApproval, BrowserRevoke, BrowserScopeChange, IdentityService, OperatorAuthority,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, Permissions},
    io,
    os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt},
    path::Path,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    task::{JoinHandle, JoinSet},
    time::timeout,
};

/// Fits a scope change that names every one of the web's projects
/// (`BROWSER_PROJECT_LIMIT`) with every capability and 512-byte IDs (CL-592).
const FRAME_BYTES: u64 = 4 * 1024 * 1024;
const IO_TIME: Duration = Duration::from_secs(5);
const CONNECTIONS: usize = 4;

pub(super) struct Admin {
    identity: Arc<IdentityService>,
    operator: OperatorAuthority,
    origin: Origin,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Versioned {
    version: u32,
    request: Command,
}

#[derive(Deserialize)]
#[serde(
    tag = "command",
    content = "input",
    rename_all = "kebab-case",
    deny_unknown_fields
)]
enum Command {
    #[serde(rename = "reader-approve")]
    Approve(BrowserApproval),
    #[serde(rename = "reader-set-scope")]
    SetScope(BrowserScopeChange),
    #[serde(rename = "reader-revoke")]
    Revoke(BrowserRevoke),
}

impl Admin {
    pub(super) fn new(
        identity: Arc<IdentityService>,
        operator: OperatorAuthority,
        origin: Origin,
    ) -> Self {
        Self {
            identity,
            operator,
            origin,
        }
    }

    pub(super) fn spawn(self, path: &Path) -> io::Result<JoinHandle<()>> {
        let listener = bind(path)?;
        let admin = Arc::new(self);
        Ok(tokio::spawn(serve(listener, admin)))
    }

    async fn handle(&self, mut stream: UnixStream) -> io::Result<()> {
        require_root(&stream)?;
        let request = read_frame(&mut stream).await?;
        let response = self.respond(&request).await;
        stream.write_all(&response).await?;
        stream.shutdown().await
    }

    async fn respond(&self, bytes: &[u8]) -> Vec<u8> {
        let response = match decode::<Versioned>(bytes) {
            Ok(Versioned {
                version: 1,
                request,
            }) => self.execute(request).await,
            _ => Err(checklist_store_core::Error::InvalidInput),
        };
        let body = match response {
            Ok(data) => json!({"version":1,"ok":true,"data":data}),
            Err(error) => json!({"version":1,"ok":false,"error":error.code()}),
        };
        body.to_string().into_bytes()
    }

    async fn execute(&self, command: Command) -> Result<Value, checklist_store_core::Error> {
        match command {
            Command::Approve(input) => {
                let approved = self
                    .identity
                    .approve_browser_reader(&self.operator, input, &self.origin)
                    .await?;
                serde_json::to_value(approved).map_err(|_| checklist_store_core::Error::Conflict)
            }
            Command::SetScope(input) => {
                self.identity
                    .set_browser_reader_scope(&self.operator, input)
                    .await
            }
            Command::Revoke(input) => {
                self.identity
                    .revoke_browser_reader(&self.operator, input)
                    .await
            }
        }
    }
}

async fn serve(listener: UnixListener, admin: Arc<Admin>) {
    let mut peers = JoinSet::new();
    loop {
        let result = tokio::select! {
            _accepted = listener.accept(), if peers.len() < CONNECTIONS => _accepted,
            _ = peers.join_next(), if !peers.is_empty() => continue,
        };
        let Ok((stream, _)) = result else {
            return;
        };
        peers.spawn(handle_peer(admin.clone(), stream));
    }
}

async fn handle_peer(admin: Arc<Admin>, stream: UnixStream) {
    let _ = timeout(IO_TIME, admin.handle(stream)).await;
}

fn bind(path: &Path) -> io::Result<UnixListener> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid admin socket directory"))?;
    let (_, peer) = UnixStream::pair()?;
    check_directory(parent, peer.peer_cred()?.uid())?;
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "browser admin socket path already exists",
            ));
        }
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.file_type().is_socket() || metadata.mode() & 0o7777 != 0o600 {
        return Err(io::Error::other("invalid browser admin socket metadata"));
    }
    Ok(listener)
}

fn check_directory(parent: &Path, uid: u32) -> io::Result<()> {
    if parent.canonicalize()? != parent {
        return Err(io::Error::other(
            "browser admin directory must be canonical",
        ));
    }
    let directory = fs::symlink_metadata(parent)?;
    if directory.uid() != uid || directory.mode() & 0o7777 != 0o700 || !directory.is_dir() {
        return Err(io::Error::other(
            "invalid browser admin directory ownership or mode",
        ));
    }
    for ancestor in parent.ancestors().skip(1) {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || metadata.uid() != 0 || metadata.mode() & 0o022 != 0 {
            return Err(io::Error::other("invalid browser admin directory ancestor"));
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn require_root(stream: &UnixStream) -> io::Result<()> {
    if stream.peer_cred()?.uid() == 0 {
        return Ok(());
    }
    Err(io::Error::new(
        io::ErrorKind::PermissionDenied,
        "browser admin requires Linux UID 0",
    ))
}

#[cfg(not(target_os = "linux"))]
fn require_root(_stream: &UnixStream) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "browser admin requires Linux SO_PEERCRED",
    ))
}

async fn read_frame(stream: &mut UnixStream) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    stream.take(FRAME_BYTES + 1).read_to_end(&mut frame).await?;
    if frame.len() > FRAME_BYTES as usize {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "browser admin frame exceeds limit",
        ));
    }
    Ok(frame)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn admin_checks_the_kernel_uid() {
        let (left, right) = UnixStream::pair().unwrap();
        assert_eq!(
            require_root(&left).is_ok(),
            cfg!(target_os = "linux") && right.peer_cred().unwrap().uid() == 0
        );
    }

    #[test]
    fn admin_commands_are_closed_and_versioned() {
        let valid = br#"{"version":1,"request":{"command":"reader-revoke","input":{
            "issuer_id":"reader","expected_issuer_generation":1,"reason":"operator test"}}}"#;
        assert!(matches!(
            decode(valid),
            Ok(Versioned {
                version: 1,
                request: Command::Revoke(_)
            })
        ));
        assert!(
            decode::<Versioned>(br#"{"version":1,"request":{"command":"unknown","input":{}}}"#)
                .is_err()
        );
    }

    /// A scope change for every project the web reads, with the longest IDs
    /// and every capability, fits one admin frame.
    #[test]
    fn a_scope_change_for_every_web_project_fits_one_frame() {
        use checklist_domain::identity::{BROWSER_PROJECT_LIMIT, BrowserCapability};
        let projects: Vec<_> = (0..BROWSER_PROJECT_LIMIT)
            .map(|n| {
                json!({"project_id": format!("{n:04}{}", "\"".repeat(508)),
                       "capabilities": BrowserCapability::ALL,
                       "expected_generation": i64::MAX})
            })
            .collect();
        let frame = json!({"version":1,"request":{"command":"reader-set-scope","input":{
            "issuer_id": uuid::Uuid::nil().to_string(), "expected_issuer_generation": i64::MAX,
            "projects": projects, "reason": "r".repeat(512)}}})
        .to_string();
        assert!(frame.len() as u64 <= FRAME_BYTES, "{} bytes", frame.len());
        assert!(matches!(
            decode(frame.as_bytes()),
            Ok(Versioned {
                version: 1,
                request: Command::SetScope(_)
            })
        ));
    }
}
