//! Recorded desktop facts for the loopback service gate. This module has no native effects.

use super::{ClaudeRegistration, Lifecycle};
use crate::desktop_providers::{
    DispatchError, Target,
    claude::{self, ClaudeHost, Endpoint, PeerWrite, Receipts, peer::Peer},
};
use checklist_cli_native_codex::desktop_providers::{
    CodexHost, OpenEvidence, OpenResult, QueueItem, QueueWrite,
    policy::{self, HostIdentity, Inspection, ProcessRole, ProcessScan, Queue, Thread},
};
use checklist_cli_native_proof::desktop::lifecycle::{self, Bound, Process, Registry};
use checklist_client::commands::Machine;
use serde_json::Value;
use std::io;
use tokio::net::UnixStream;
use uuid::Uuid;

pub(super) fn check(machine: &Machine, target: &Target) -> io::Result<()> {
    if machine.origin().starts_with("https://127.0.0.1:")
        && target.installation.starts_with("fixture-")
    {
        return Ok(());
    }
    Err(io::Error::other(
        "desktop fixtures require a disposable loopback installation",
    ))
}

pub(super) struct Codex;

impl CodexHost for Codex {
    fn inspect(&mut self, target: &Target) -> Option<Inspection> {
        let host = HostIdentity {
            pid: 821,
            started_at: 23,
            executable: "/Applications/Fixture.app/Contents/MacOS/codex".into(),
            file_device: 1,
            file_inode: 4,
        };
        let scan = || ProcessScan {
            complete: true,
            host: Some(host.clone()),
            processes: vec![policy::Process {
                role: ProcessRole::AppHost,
                arguments: Vec::new(),
                holds_rollout: false,
            }],
        };
        Some(Inspection {
            thread: Thread {
                thread_id: target.conversation,
                source: Some("vscode".into()),
                archived: false,
                selected: true,
                root: true,
            },
            registered_process: (host.pid, host.started_at),
            before_signing: scan(),
            signed_host: Some(host.clone()),
            queue: Queue::Empty,
            after_queue_read: scan(),
        })
    }

    fn queue(&mut self, _host: &HostIdentity, _conversation: Uuid, content: &str) -> QueueWrite {
        if content.starts_with("Checklist note ") {
            QueueWrite::Accepted(None)
        } else {
            QueueWrite::RefusedBeforeSpawn
        }
    }

    fn item(&mut self, _target: &Target, _item_id: &str) -> QueueItem {
        QueueItem::Unreadable
    }

    fn open_evidence(&mut self, _target: &Target) -> Option<OpenEvidence> {
        None
    }

    fn open(&mut self, _host: &HostIdentity, _conversation: Uuid) -> OpenResult {
        OpenResult::Refused
    }
}

impl Lifecycle for Codex {
    async fn closure(&self, machine: &Machine, target: &Target) -> Result<Value, DispatchError> {
        lifecycle::record(
            machine,
            target,
            Bound {
                target,
                evidence: Process::Shared,
            },
            Bound {
                target,
                evidence: Registry::Present,
            },
        )
        .await
    }
}

pub(super) struct Claude(Endpoint);

impl Claude {
    pub(super) fn bind(target: &Target) -> io::Result<Self> {
        // SAFETY: getppid and geteuid return the recorded callback sender's kernel identity.
        let pid = u32::try_from(unsafe { libc::getppid() }).map_err(io::Error::other)?;
        Ok(Self(Endpoint {
            conversation: target.conversation,
            peer: Peer {
                pid,
                uid: unsafe { libc::geteuid() },
                started_at: 7,
            },
            path: format!("/fixture/{pid}.sock").into(),
            device: 1,
            inode: 2,
        }))
    }
}

impl ClaudeHost for Claude {
    fn endpoint(&self, target: &Target) -> Option<Endpoint> {
        (target.conversation == self.0.conversation).then(|| self.0.clone())
    }

    fn reply_address(&self) -> &str {
        "uds:/fixture/callback.sock"
    }

    async fn write(&self, endpoint: &Endpoint, frame: &[u8]) -> PeerWrite {
        if endpoint == &self.0 && !frame.is_empty() {
            PeerWrite::Written
        } else {
            PeerWrite::RefusedBeforeWrite
        }
    }
}

impl Lifecycle for Claude {
    async fn closure(&self, machine: &Machine, target: &Target) -> Result<Value, DispatchError> {
        lifecycle::record(
            machine,
            target,
            Bound {
                target,
                evidence: Process::Gone {
                    digest: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
                },
            },
            Bound {
                target,
                evidence: Registry::Absent {
                    digest: "abcdef0123456789abcdef0123456789abcdef0123456789abcdef0123456789",
                },
            },
        )
        .await
    }
}

impl ClaudeRegistration for Claude {
    async fn callback(
        &self,
        machine: &Machine,
        receipts: &Receipts,
        stream: UnixStream,
    ) -> Result<bool, DispatchError> {
        claude::receive(machine, self, receipts, stream, |socket| {
            let actual = socket.peer_cred().ok()?;
            let peer = Peer {
                pid: u32::try_from(actual.pid()?).ok()?,
                uid: actual.uid(),
                started_at: self.0.peer.started_at,
            };
            (peer == self.0.peer).then_some(peer)
        })
        .await
    }
}
