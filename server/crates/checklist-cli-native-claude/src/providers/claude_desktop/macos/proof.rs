use super::{Endpoint, PeerWrite, write};
use crate::desktop::peer::envelope;
use checklist_client::commands::{Digest, mcp::channel::CONVERSATION_PROOF_TOOL};
use std::io;
use uuid::Uuid;

/// A qualified launcher supplies this exact endpoint and its broker-owned
/// reply address. Socket ownership and the signed worker are checked at write.
pub struct ProofRelay {
    endpoint: Endpoint,
    reply_address: String,
}

impl ProofRelay {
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

    pub async fn deliver(
        &self,
        attempt: Uuid,
        sealed: &str,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let refused = || io::Error::other("Claude proof delivery was not verified");
        let content = format!(
            "Checklist conversation proof. Call {CONVERSATION_PROOF_TOOL} using sealed_challenge: {sealed}"
        );
        let frame = envelope(&content, attempt, &self.reply_address).ok_or_else(refused)?;
        match write(&self.endpoint, &frame, || check().is_ok()).await {
            PeerWrite::Written => Ok(()),
            PeerWrite::RefusedBeforeWrite | PeerWrite::Uncertain => Err(refused()),
        }
    }
}
