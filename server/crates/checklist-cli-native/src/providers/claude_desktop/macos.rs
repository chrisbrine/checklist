//! Kernel-attributed local socket transport for the trusted desktop broker.

use super::{Endpoint, PeerWrite, peer::Peer};
use crate::desktop_providers::macos::process_start;
use std::{
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt},
    },
    time::Duration,
};
use tokio::{
    io::AsyncWriteExt,
    net::UnixStream,
    time::{Instant, timeout_at},
};

fn verified_peer(socket: &UnixStream) -> Option<Peer> {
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

async fn write(endpoint: &Endpoint, frame: &[u8]) -> PeerWrite {
    let current_endpoint = || {
        std::fs::symlink_metadata(&endpoint.path).is_ok_and(|m| {
            m.file_type().is_socket()
                && m.uid() == endpoint.peer.uid
                && m.dev() == endpoint.device
                && m.ino() == endpoint.inode
        })
    };
    if frame.is_empty() || frame.len() > 256 * 1024 || !current_endpoint() {
        return PeerWrite::RefusedBeforeWrite;
    }
    let deadline = Instant::now() + Duration::from_secs(5);
    let Ok(Ok(mut socket)) = timeout_at(deadline, UnixStream::connect(&endpoint.path)).await else {
        return PeerWrite::RefusedBeforeWrite;
    };
    if !current_endpoint() || verified_peer(&socket) != Some(endpoint.peer) {
        return PeerWrite::RefusedBeforeWrite;
    }
    match timeout_at(deadline, socket.write_all(frame)).await {
        Ok(Ok(())) => PeerWrite::Written,
        _ => PeerWrite::Uncertain,
    }
}

use super::{ClaudeHost, Receipts};
use crate::desktop_providers::{
    DispatchError, Provider, Target,
    lifecycle::{self, Bound, Process, Registry},
    macos::{home_directory, processes, signature},
};
use checklist_client::commands::Machine;
use serde::Deserialize;
use serde_json::Value;
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use tokio::net::UnixListener;
use uuid::Uuid;

const REGISTRY_BYTES: usize = 16 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NativeRecord {
    pid: u32,
    session_id: Uuid,
    cwd: PathBuf,
    messaging_socket_path: Option<PathBuf>,
}

/// Bound to a signed, dedicated peer and the launch the trusted Mac broker
/// observed for this enrollment. Listener ownership stays with that broker.
pub(crate) struct RegisteredHost {
    target: Target,
    executable: PathBuf,
    root: PathBuf,
    workspace: PathBuf,
    endpoint: Endpoint,
    reply: String,
}

impl RegisteredHost {
    pub(crate) fn bind(
        target: Target,
        pid: u32,
        start_micros: u64,
        workspace: &Path,
        listener: &UnixListener,
    ) -> Option<Self> {
        if target.provider != Provider::Claude || target.conversation.is_nil() {
            return None;
        }
        // SAFETY: getuid has no arguments.
        let uid = unsafe { libc::getuid() };
        let home = home_directory()?;
        let workspace = workspace.canonicalize().ok()?;
        let reply = verified_listener(listener, uid)?;
        let executable = processes::executable(pid)?;
        if executable.file_name().is_none_or(|name| name != "claude") {
            return None;
        }
        let root = home.join(".claude/sessions");
        let peer = Peer {
            pid,
            uid,
            started_at: start_micros,
        };
        let endpoint = observe_endpoint(&target, &executable, &root, &workspace, peer)?;
        Some(Self {
            target,
            executable,
            workspace,
            root,
            endpoint,
            reply,
        })
    }

    /// Both witness sources are read from the exact originally bound identity.
    /// An absent registry file and a still-running process return unknown.
    pub(crate) async fn record_closure(&self, machine: &Machine) -> Result<Value, DispatchError> {
        let peer = self.endpoint.peer;
        let process_before = process_status(peer);
        let registry_before = registry(&self.root, peer);
        let process_after = process_status(peer);
        let registry_after = registry(&self.root, peer);
        let process_digest = evidence_digest(b"claude-process-observation", peer, &self.target);
        let registry_digest = evidence_digest(b"claude-registry-observation", peer, &self.target);
        let process = match (process_before, process_after) {
            (CurrentProcess::Gone, CurrentProcess::Gone) => Process::Gone {
                digest: &process_digest,
            },
            (CurrentProcess::Replaced, CurrentProcess::Replaced) => Process::Replaced {
                digest: &process_digest,
            },
            (CurrentProcess::Present, CurrentProcess::Present) => Process::Present,
            _ => Process::Unavailable,
        };
        let registry = registry_status(
            self.target.conversation,
            registry_before,
            registry_after,
            &registry_digest,
        );
        lifecycle::record(
            machine,
            &self.target,
            Bound {
                target: &self.target,
                evidence: process,
            },
            Bound {
                target: &self.target,
                evidence: registry,
            },
        )
        .await
    }
}

impl ClaudeHost for RegisteredHost {
    fn endpoint(&self, target: &Target) -> Option<Endpoint> {
        if target != &self.target {
            return None;
        }
        let current = observe_endpoint(
            target,
            &self.executable,
            &self.root,
            &self.workspace,
            self.endpoint.peer,
        )?;
        (current == self.endpoint).then_some(current)
    }

    fn reply_address(&self) -> &str {
        &self.reply
    }

    async fn write(&self, endpoint: &Endpoint, frame: &[u8]) -> PeerWrite {
        if endpoint != &self.endpoint {
            return PeerWrite::RefusedBeforeWrite;
        }
        write(&self.endpoint, frame).await
    }
}

fn observe_endpoint(
    target: &Target,
    executable: &Path,
    root: &Path,
    workspace: &Path,
    peer: Peer,
) -> Option<Endpoint> {
    if process_start(peer.pid) != Some((peer.uid, peer.started_at))
        || processes::executable(peer.pid).as_deref() != Some(executable)
        || !signature::verifies(peer.pid, executable, true)
    {
        return None;
    }
    let row = registry(root, peer).ok()??;
    if row.session_id != target.conversation || !row.cwd.canonicalize().ok()?.starts_with(workspace)
    {
        return None;
    }
    let path = row.messaging_socket_path?;
    let socket = std::fs::symlink_metadata(&path).ok()?;
    if !socket.file_type().is_socket()
        || socket.uid() != peer.uid
        || process_start(peer.pid) != Some((peer.uid, peer.started_at))
    {
        return None;
    }
    let endpoint = Endpoint {
        conversation: row.session_id,
        peer,
        path,
        device: socket.dev(),
        inode: socket.ino(),
    };
    endpoint.permits(target).then_some(endpoint)
}

/// The broker accepted this stream on the listener supplied at bind. The
/// kernel selects the source, and the original receipt selects the message.
pub(crate) async fn receive(
    machine: &Machine,
    host: &RegisteredHost,
    receipts: &Receipts,
    stream: UnixStream,
) -> Result<bool, DispatchError> {
    super::receive(machine, host, receipts, stream, |stream| {
        verified_peer(stream).filter(|peer| *peer == host.endpoint.peer)
    })
    .await
}

fn verified_listener(listener: &UnixListener, uid: u32) -> Option<String> {
    let address = listener.local_addr().ok()?;
    let path = address.as_pathname()?;
    let socket = std::fs::symlink_metadata(path).ok()?;
    let directory = std::fs::symlink_metadata(path.parent()?).ok()?;
    if !socket.file_type().is_socket()
        || socket.uid() != uid
        || !directory.is_dir()
        || directory.uid() != uid
        || directory.mode() & 0o077 != 0
    {
        return None;
    }
    Some(format!("uds:{}", path.to_str()?))
}

fn registry(root: &Path, peer: Peer) -> io::Result<Option<NativeRecord>> {
    let directory = std::fs::symlink_metadata(root)?;
    let unchanged_directory = || {
        std::fs::symlink_metadata(root).is_ok_and(|current| {
            current.is_dir()
                && current.uid() == peer.uid
                && current.mode() & 0o022 == 0
                && current.dev() == directory.dev()
                && current.ino() == directory.ino()
        })
    };
    if !directory.is_dir() || directory.uid() != peer.uid || directory.mode() & 0o022 != 0 {
        return Err(io::Error::other("unverified registry directory"));
    }
    let path = root.join(format!("{}.json", peer.pid));
    let mut file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(&path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound && unchanged_directory() => {
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let secure =
        |m: &std::fs::Metadata| m.is_file() && m.uid() == peer.uid && m.mode() & 0o022 == 0;
    let metadata = file.metadata()?;
    if !secure(&metadata) {
        return Err(io::Error::other("unverified registry file"));
    }
    let mut data = Vec::new();
    (&mut file)
        .take((REGISTRY_BYTES + 1) as u64)
        .read_to_end(&mut data)?;
    let after = file.metadata()?;
    let current = std::fs::symlink_metadata(path)?;
    let unchanged_file = |m: &std::fs::Metadata| {
        secure(m)
            && m.dev() == metadata.dev()
            && m.ino() == metadata.ino()
            && m.len() == metadata.len()
            && m.mtime() == metadata.mtime()
            && m.mtime_nsec() == metadata.mtime_nsec()
    };
    if !unchanged_file(&after)
        || !unchanged_file(&current)
        || !unchanged_directory()
        || after.len() != data.len() as u64
    {
        return Err(io::Error::other("registry changed"));
    }
    parse_record(&data, peer.pid).map(Some)
}

fn parse_record(data: &[u8], expected_pid: u32) -> io::Result<NativeRecord> {
    let invalid = || io::Error::other("unrecognized registry record");
    if data.len() > REGISTRY_BYTES {
        return Err(invalid());
    }
    let record: NativeRecord = serde_json::from_slice(data).map_err(|_| invalid())?;
    if !(2..=i32::MAX as u32).contains(&record.pid)
        || record.pid != expected_pid
        || record.session_id.is_nil()
        || !record.cwd.is_absolute()
        || record.cwd.as_os_str().as_encoded_bytes().contains(&0)
    {
        return Err(invalid());
    }
    Ok(record)
}

fn registry_status<'a>(
    conversation: Uuid,
    before: io::Result<Option<NativeRecord>>,
    after: io::Result<Option<NativeRecord>>,
    digest: &'a str,
) -> Registry<'a> {
    match (before, after) {
        (Ok(None), Ok(None)) => Registry::Absent { digest },
        (Ok(Some(first)), Ok(Some(second)))
            if first.pid == second.pid
                && first.session_id == second.session_id
                && first.cwd == second.cwd =>
        {
            if first.session_id == conversation {
                Registry::Present
            } else {
                Registry::Replaced { digest }
            }
        }
        _ => Registry::Unavailable,
    }
}

#[derive(Clone, Copy)]
enum CurrentProcess {
    Present,
    Replaced,
    Gone,
    Unknown,
}

fn process_status(peer: Peer) -> CurrentProcess {
    match process_start(peer.pid) {
        Some((uid, start)) if uid == peer.uid && start == peer.started_at => {
            CurrentProcess::Present
        }
        Some((uid, start)) if uid == peer.uid && start > peer.started_at => {
            CurrentProcess::Replaced
        }
        None if processes::gone(peer.pid) => CurrentProcess::Gone,
        _ => CurrentProcess::Unknown,
    }
}

fn evidence_digest(label: &[u8], peer: Peer, target: &Target) -> String {
    let mut sha = ring::digest::Context::new(&ring::digest::SHA256);
    sha.update(label);
    sha.update(&peer.pid.to_be_bytes());
    sha.update(&peer.started_at.to_be_bytes());
    sha.update(target.conversation.as_bytes());
    sha.update(&target.recipient_generation.to_be_bytes());
    sha.finish()
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_registry_malformed_replacements_are_never_closure_evidence() {
        let original = Uuid::new_v4();
        let replacement = Uuid::new_v4();
        let record = |pid, session, cwd| {
            serde_json::to_vec(&json!({"pid":pid,"sessionId":session,"cwd":cwd})).unwrap()
        };
        let observe = |bytes: &[u8]| parse_record(bytes, 42).map(Some);
        for malformed in [
            record(json!(42), json!(Uuid::nil()), json!("/fixtures/work")),
            record(json!(42), json!(replacement), json!("fixtures/work")),
            record(json!(42), json!("bad uuid"), json!("/fixtures/work")),
            record(json!(43), json!(replacement), json!("/fixtures/work")),
            record(json!(true), json!(replacement), json!("/fixtures/work")),
        ] {
            assert!(matches!(
                registry_status(
                    original,
                    observe(&malformed),
                    observe(&malformed),
                    "fixture"
                ),
                Registry::Unavailable
            ));
        }
        let valid = record(json!(42), json!(replacement), json!("/fixtures/work"));
        assert!(matches!(
            registry_status(original, observe(&valid), observe(&valid), "fixture"),
            Registry::Replaced { .. }
        ));
        assert!(matches!(
            registry_status(original, Ok(None), observe(&valid), "fixture"),
            Registry::Unavailable
        ));
    }
}
