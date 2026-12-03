//! Qualify and read provider evidence on a protected Codex connection.

use crate::desktop_providers::Target;
use checklist_client::commands::{
    BrokerBinding, Error, Machine,
    mcp::channel::{read_frame_into, write_frame},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    io,
    os::fd::{AsRawFd, RawFd},
    time::Duration,
};
use tokio::{io::BufReader, net::UnixStream, time::timeout};
use uuid::Uuid;

pub const CAPABILITY: &str = "codex_handoff_report";
const CREATE: &str = "codex_app.create_thread";
const PROTOCOL: &str = "checklist.codex_handoff.v1";
const BUDGET: Duration = Duration::from_secs(5);
const MAX_EVENT_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Source {
    Native {
        fd: RawFd,
        pid: u32,
        start_micros: u64,
    },
    #[cfg(all(target_os = "linux", debug_assertions))]
    Fixture { fd: RawFd },
}

impl Source {
    pub fn fixture(&self, _origin: &str, _binding: &BrokerBinding) -> bool {
        match *self {
            Self::Native { .. } => false,
            #[cfg(all(target_os = "linux", debug_assertions))]
            Self::Fixture { .. } => {
                _origin.starts_with("https://127.0.0.1:")
                    && _binding.native_installation.starts_with("fixture-")
                    && _binding.binding_scope == "codex_desktop"
                    && _binding.provider == "codex"
                    && _binding.subagent.is_none()
            }
        }
    }

    pub fn matches_launch(&self, _pid: u32, _start_micros: u64) -> bool {
        match *self {
            Self::Native {
                pid, start_micros, ..
            } => (pid, start_micros) == (_pid, _start_micros),
            #[cfg(all(target_os = "linux", debug_assertions))]
            Self::Fixture { .. } => true,
        }
    }

    pub async fn qualify(self, _origin: &str, binding: &BrokerBinding) -> Option<Protected> {
        if binding.provider != "codex"
            || binding.binding_scope != "codex_desktop"
            || binding.subagent.is_some()
            || binding.parent_session.is_some()
            || !Uuid::parse_str(&binding.conversation)
                .is_ok_and(|id| !id.is_nil() && id.to_string() == binding.conversation)
        {
            return None;
        }

        let fd = match self {
            Self::Native { fd, .. } => fd,
            #[cfg(all(target_os = "linux", debug_assertions))]
            Self::Fixture { fd } if self.fixture(_origin, binding) => fd,
            #[cfg(all(target_os = "linux", debug_assertions))]
            Self::Fixture { .. } => return None,
        };
        let mut protected = Protected {
            socket: BufReader::new(crate::host::inherited_stream(fd).ok()?),
            frame: Vec::new(),
            source: self,
            scope: json!({
                "installation":binding.native_installation,
                "conversation":binding.conversation,
                "workspace_id":binding.workspace_id,
                "root_ref":binding.root_ref,
                "root_fingerprint":binding.root_fingerprint,
            }),
        };
        if !protected.is_current() {
            return None;
        }
        let mut probe = json!({
            "kind":"qualify","protocol":PROTOCOL,"challenge":Uuid::new_v4(),
            "scope":protected.scope,"tool":CREATE,
        });
        let exchange = async {
            write_frame(protected.socket.get_mut(), &probe).await?;
            protected.read::<Value>().await
        };
        let reply = timeout(BUDGET, exchange).await.ok()?.ok()?;
        probe["kind"] = json!("qualified");
        (reply == probe && protected.is_current()).then_some(protected)
    }
}

pub struct Protected {
    socket: BufReader<UnixStream>,
    frame: Vec<u8>,
    source: Source,
    scope: Value,
}

impl Protected {
    pub fn is_current(&self) -> bool {
        let socket = self.socket.get_ref();
        let mut poll = libc::pollfd {
            fd: socket.as_raw_fd(),
            events: 0,
            revents: 0,
        };
        // SAFETY: poll accepts one initialized descriptor and never waits here.
        if unsafe { libc::poll(&mut poll, 1, 0) } < 0 || poll.revents != 0 {
            return false;
        }
        match self.source {
            #[cfg(target_os = "macos")]
            Source::Native {
                pid, start_micros, ..
            } => crate::desktop_providers::macos::handoff_peer(socket, pid, start_micros),
            #[cfg(not(target_os = "macos"))]
            Source::Native { .. } => false,
            #[cfg(all(target_os = "linux", debug_assertions))]
            Source::Fixture { .. } => {
                // SAFETY: geteuid takes no arguments.
                socket
                    .peer_cred()
                    .is_ok_and(|peer| peer.uid() == unsafe { libc::geteuid() })
            }
        }
    }

    async fn read<T: for<'de> Deserialize<'de>>(&mut self) -> io::Result<T> {
        let frame = read_frame_into(&mut self.socket, MAX_EVENT_BYTES, &mut self.frame)
            .await?
            .ok_or_else(|| io::Error::other("Codex event source closed"))?;
        serde_json::from_slice(&frame)
            .map_err(|_| io::Error::other("invalid protected Codex frame"))
    }

    pub async fn report(
        &mut self,
        machine: &Machine,
        target: &Target,
        expected: Expected,
    ) -> Result<Option<Value>, Error> {
        if !self.is_current() {
            return Ok(None);
        }
        let envelope: Envelope = match timeout(BUDGET, self.read()).await {
            Ok(Ok(envelope)) => envelope,
            _ => return Ok(None),
        };
        if !self.is_current()
            || envelope.protocol != PROTOCOL
            || envelope.scope != self.scope
            || envelope.project_id != target.project_id
        {
            return Ok(None);
        }
        let Some(observation) = expected.observation(envelope.event, target) else {
            return Ok(None);
        };
        machine
            .observations(json!({"target":target.wire(),"observation":observation}))
            .await
            .map(Some)
    }
}

/// Correlation references retained by the trusted supervisor from the
/// authorized invocation or the signed owner preparation, before reading the
/// independent provider event.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Expected {
    Start {
        task_id: String,
        attempt_id: Uuid,
        request_id: Uuid,
    },
    OwnerSend {
        task_id: String,
        preparation_id: Uuid,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    protocol: String,
    scope: Value,
    project_id: String,
    event: Event,
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum Event {
    CreateReply {
        tool: String,
        task_id: String,
        attempt_id: Uuid,
        request_id: Uuid,
        outcome: StartOutcome,
    },
    OwnerSend {
        task_id: String,
        preparation_id: Uuid,
        thread_id: Uuid,
    },
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
enum StartOutcome {
    Created { thread_id: Uuid },
    Unavailable {},
    Refused {},
    Failed {},
}

impl Expected {
    fn observation(self, event: Event, target: &Target) -> Option<Value> {
        match (self, event) {
            (
                Self::Start {
                    task_id,
                    attempt_id,
                    request_id,
                },
                Event::CreateReply {
                    tool,
                    task_id: echoed_task,
                    attempt_id: echoed_attempt,
                    request_id: echoed_request,
                    outcome,
                },
            ) if tool == CREATE
                && task_id == echoed_task
                && !attempt_id.is_nil()
                && attempt_id == echoed_attempt
                && !request_id.is_nil()
                && request_id == echoed_request =>
            {
                let outcome = match outcome {
                    StartOutcome::Created { thread_id }
                        if !thread_id.is_nil() && thread_id != target.conversation =>
                    {
                        json!({"state":"created","thread_id":thread_id})
                    }
                    StartOutcome::Created { .. } => return None,
                    StartOutcome::Unavailable {} => json!({"state":"unavailable"}),
                    StartOutcome::Refused {} => json!({"state":"refused"}),
                    StartOutcome::Failed {} => json!({"state":"failed"}),
                };
                Some(
                    json!({"kind":"codex_handoff_start","task_id":task_id,"attempt_id":attempt_id,"outcome":outcome}),
                )
            }
            (
                Self::OwnerSend {
                    task_id,
                    preparation_id,
                },
                Event::OwnerSend {
                    task_id: echoed_task,
                    preparation_id: echoed_preparation,
                    thread_id,
                },
            ) if task_id == echoed_task
                && !preparation_id.is_nil()
                && preparation_id == echoed_preparation
                && thread_id == target.conversation =>
            {
                Some(
                    json!({"kind":"codex_handoff_owner_send","task_id":task_id,"preparation_id":preparation_id}),
                )
            }
            _ => None,
        }
    }
}
