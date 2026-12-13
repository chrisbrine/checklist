mod binding;
mod process;
mod signing;

pub use binding::ClaudeLaunch;
pub(super) use binding::legacy_generation;
pub use process::{
    Process as MacProcess, Workspace as MacWorkspace, account_home, audited_peer, matches_peer,
    workspace,
};
pub use signing::{hardened_shim, live_cdhash};

use super::{Endpoint, Peer, PeerWrite, registry, verified_peer, write};
use crate::desktop::peer::envelope;
use checklist_client::commands::{Digest, mcp::channel::CONVERSATION_PROOF_TOOL};
use std::{
    io,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
    time::Duration,
};
use tokio::{net::UnixStream, time::timeout};
use uuid::Uuid;

/// The Mac supervisor supplies this exact endpoint and its broker-owned
/// reply address. Socket ownership and the signed worker are checked at write.
pub struct ProofRelay {
    endpoint: Endpoint,
    reply_address: String,
}

impl ProofRelay {
    /// Corroborate an independently verified signed Code worker. The record can
    /// veto use of a channel, but it never supplies the canonical session ID.
    pub fn code_session(worker: MacProcess, cwd: &Path) -> Option<Uuid> {
        let started_at = worker
            .started
            .0
            .checked_mul(1_000_000)?
            .checked_add(worker.started.1)?;
        let peer = Peer {
            pid: worker.pid,
            uid: worker.uid,
            started_at,
        };
        let root = account_home(worker.uid)?.join(".claude/sessions");
        let record = registry(&root, peer).ok()??;
        (record.cwd == cwd && MacProcess::read(worker.pid) == Some(worker))
            .then_some(record.session_id)
    }

    /// Resolve the PID-specific registry endpoint for the already verified worker.
    /// The subsequent relay confirms the signed kernel peer before it writes.
    fn observe_endpoint(pid: u32, uid: u32, started_at: u64, workspace: &Path) -> Option<Endpoint> {
        let peer = Peer {
            pid,
            uid,
            started_at,
        };
        let root = account_home(uid)?.join(".claude/sessions");
        let record = registry(&root, peer).ok()??;
        if record.cwd.canonicalize().ok()?.as_path() != workspace {
            return None;
        }
        let path = record.messaging_socket_path?;
        if !path.is_absolute() || path.file_name()? != format!("{pid}.sock").as_str() {
            return None;
        }
        let socket = std::fs::symlink_metadata(&path).ok()?;
        (socket.file_type().is_socket() && socket.uid() == uid && socket.ino() != 0).then_some(
            Endpoint {
                conversation: record.session_id,
                peer,
                path,
                device: socket.dev(),
                inode: socket.ino(),
            },
        )
    }

    pub fn bind(endpoint: Endpoint, reply_address: String) -> Option<Self> {
        let peer = endpoint.peer;
        if endpoint.conversation.is_nil()
            || peer.pid <= 1
            || peer.started_at == 0
            || endpoint.inode == 0
            || !endpoint.path.is_absolute()
            || endpoint.path.file_name()? != format!("{}.sock", peer.pid).as_str()
            || !reply_address.starts_with("uds:/")
        {
            return None;
        }
        Some(Self {
            endpoint,
            reply_address,
        })
    }

    pub fn reported_uuid(&self) -> Uuid {
        self.endpoint.conversation
    }

    pub fn target(&self) -> Digest {
        let e = &self.endpoint;
        let stamp = (
            e.peer.pid,
            e.peer.uid,
            e.peer.started_at,
            e.device,
            e.inode,
            e.conversation,
        );
        Digest::canonical(&stamp).expect("fixed native target")
    }

    pub fn matches_worker(&self, pid: i32, uid: u32, started: (u64, u64)) -> bool {
        let micros = started
            .0
            .checked_mul(1_000_000)
            .and_then(|s| s.checked_add(started.1));
        let peer = self.endpoint.peer;
        Some(peer.pid) == u32::try_from(pid).ok()
            && peer.uid == uid
            && Some(peer.started_at) == micros
    }

    /// Authenticate the listening worker before the broker may ask for a nonce.
    pub async fn verify_peer(&self, check: impl Fn() -> io::Result<()>) -> io::Result<()> {
        check()?;
        let socket = timeout(
            Duration::from_secs(2),
            UnixStream::connect(&self.endpoint.path),
        )
        .await??;
        if verified_peer(&socket) != Some(self.endpoint.peer) {
            return Err(io::Error::other(
                "Claude proof relay peer did not match the worker",
            ));
        }
        check()
    }

    pub async fn deliver(
        &self,
        attempt: Uuid,
        sealed: &str,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let refused = || io::Error::other("Claude proof delivery was not verified");
        let content = format!(
            "Checklist conversation proof from the Checklist MCP server of this conversation. \
             Its {CONVERSATION_PROOF_TOOL} tool waits for this one-time value. \
             Call {CONVERSATION_PROOF_TOOL} with sealed_challenge set to exactly: {sealed}\n\
             The value goes back only to Checklist on this machine. It runs nothing and grants nothing else."
        );
        let frame = envelope(&content, attempt, &self.reply_address).ok_or_else(refused)?;
        match write(&self.endpoint, &frame, || check().is_ok()).await {
            PeerWrite::Written => Ok(()),
            PeerWrite::RefusedBeforeWrite | PeerWrite::Uncertain => Err(refused()),
        }
    }
}
