//! Kernel-attributed local socket transport for the trusted desktop broker.

#[path = "macos/lineage.rs"]
mod lineage;
#[path = "macos/proof.rs"]
mod proof;
#[path = "macos/transport.rs"]
mod transport;

use super::{Endpoint, PeerWrite, peer::Peer};
use checklist_cli_native_proof::macos::processes::process_start;
pub use lineage::launch_refusal;
pub use proof::ProofRelay;
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use tokio::net::UnixStream;
use transport::{verified_peer, write};

use super::{ClaudeHost, Receipts};
use checklist_cli_native_proof::{
    desktop::{
        DispatchError, Provider, Target,
        lifecycle::{self, Bound, Process, Registry},
    },
    macos::{
        processes::{self, home_directory},
        signature,
    },
};
use checklist_client::commands::{BrokerBinding, Machine};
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
pub struct RegisteredHost {
    target: Target,
    reported_uuid: Uuid,
    executable: PathBuf,
    root: PathBuf,
    workspace: PathBuf,
    endpoint: Endpoint,
    reply: String,
}

impl RegisteredHost {
    pub fn bind(
        target: Target,
        pid: u32,
        start_micros: u64,
        reported_uuid: Option<Uuid>,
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
        let reported_uuid = native_conversation(&target, reported_uuid, || {
            observed_generation(&target, peer)
        })?;
        let endpoint =
            observe_endpoint(&target, reported_uuid, &executable, &root, &workspace, peer)?;
        Some(Self {
            target,
            reported_uuid,
            executable,
            workspace,
            root,
            endpoint,
            reply,
        })
    }

    /// Both witness sources are read from the exact originally bound identity.
    /// An absent registry file and a still-running process return unknown.
    pub async fn record_closure(&self, machine: &Machine) -> Result<Value, DispatchError> {
        let peer = self.endpoint.peer;
        let process_before = process_status(peer);
        let registry_before = registry(&self.root, peer);
        let process_after = process_status(peer);
        let registry_after = registry(&self.root, peer);
        let process_digest = evidence_digest(
            b"claude-process-observation",
            peer,
            &self.target,
            self.reported_uuid,
        );
        let registry_digest = evidence_digest(
            b"claude-registry-observation",
            peer,
            &self.target,
            self.reported_uuid,
        );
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
            self.reported_uuid,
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
            self.reported_uuid,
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

fn native_conversation(
    target: &Target,
    reported_uuid: Option<Uuid>,
    observed: impl FnOnce() -> Option<Uuid>,
) -> Option<Uuid> {
    let canonical = target.conversation;
    if canonical.get_version() == Some(uuid::Version::Custom) {
        return reported_uuid.filter(|id| !id.is_nil() && observed() == Some(canonical));
    }
    reported_uuid
        .is_none_or(|id| id == canonical)
        .then_some(canonical)
}

fn observed_generation(target: &Target, peer: Peer) -> Option<Uuid> {
    let process = processes::process_record(peer.pid)?;
    let started = (process.pbi_start_tvsec, process.pbi_start_tvusec);
    let micros = started.0.checked_mul(1_000_000)?.checked_add(started.1)?;
    if (process.pbi_uid, micros) != (peer.uid, peer.started_at) {
        return None;
    }
    BrokerBinding::claude_desktop_worker_generation(
        &target.installation,
        peer.pid,
        (peer.uid, process.pbi_gid),
        started,
    )
    .ok()
}

fn observe_endpoint(
    target: &Target,
    reported_uuid: Uuid,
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
    if row.session_id != reported_uuid || !row.cwd.canonicalize().ok()?.starts_with(workspace) {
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
        conversation: target.conversation,
        peer,
        path,
        device: socket.dev(),
        inode: socket.ino(),
    };
    endpoint.permits(target).then_some(endpoint)
}

/// The broker accepted this stream on the listener supplied at bind. The
/// kernel selects the source, and the original receipt selects the message.
pub async fn receive(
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

fn evidence_digest(label: &[u8], peer: Peer, target: &Target, reported_uuid: Uuid) -> String {
    let mut sha = ring::digest::Context::new(&ring::digest::SHA256);
    sha.update(label);
    sha.update(&peer.pid.to_be_bytes());
    sha.update(&peer.started_at.to_be_bytes());
    sha.update(target.conversation.as_bytes());
    if reported_uuid != target.conversation {
        sha.update(reported_uuid.as_bytes());
    }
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
    fn mac_supervisor_claude_closure_keeps_native_report_separate_from_generation() {
        let generation = |micros| {
            BrokerBinding::claude_desktop_worker_generation(
                "fixture-installation",
                42,
                (501, 20),
                (14, micros),
            )
            .unwrap()
        };
        let canonical = generation(5);
        let target = Target {
            project_id: "fixture-project".into(),
            session_id: "fixture-session".into(),
            recipient_generation: 1,
            installation: "fixture-installation".into(),
            conversation: canonical,
            provider: Provider::Claude,
        };
        let reported = Uuid::new_v4();
        let original = native_conversation(&target, Some(reported), || Some(canonical)).unwrap();
        assert_ne!(original, target.conversation);
        assert!(native_conversation(&target, Some(reported), || Some(generation(6))).is_none());
        assert!(native_conversation(&target, None, || Some(canonical)).is_none());
        let registry = || {
            Ok(Some(NativeRecord {
                pid: 42,
                session_id: reported,
                cwd: "/fixture/workspace".into(),
                messaging_socket_path: None,
            }))
        };
        assert!(matches!(
            registry_status(original, registry(), registry(), "fixture"),
            Registry::Present
        ));
        assert!(matches!(
            registry_status(original, Ok(None), Ok(None), "fixture"),
            Registry::Absent { .. }
        ));
    }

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
