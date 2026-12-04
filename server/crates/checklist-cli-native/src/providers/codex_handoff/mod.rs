//! Qualify and read provider evidence on a protected Codex connection.

use checklist_client::commands::{
    BrokerBinding,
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

pub(crate) const CAPABILITY: &str = "codex_handoff_report";
const CREATE: &str = "codex_app.create_thread";
const PROTOCOL: &str = "checklist.codex_handoff.v1";
const BUDGET: Duration = Duration::from_secs(5);
const MAX_EVENT_BYTES: usize = 8 * 1024;

#[derive(Clone, Copy, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Source {
    Native {
        fd: RawFd,
        #[serde(rename = "pid")]
        _pid: u32,
        #[serde(rename = "start_micros")]
        _start_micros: u64,
    },
    #[cfg(all(target_os = "linux", debug_assertions))]
    Fixture { fd: RawFd },
}

impl Source {
    pub(crate) fn fixture(&self, _origin: &str, _binding: &BrokerBinding) -> bool {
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

    #[cfg(target_os = "macos")]
    pub(crate) fn matches_launch(&self, pid: u32, start_micros: u64) -> bool {
        let Self::Native {
            _pid,
            _start_micros,
            ..
        } = *self;
        (_pid, _start_micros) == (pid, start_micros)
    }

    pub(crate) async fn qualify(self, _origin: &str, binding: &BrokerBinding) -> Option<Protected> {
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
            socket: BufReader::new(checklist_cli_host::inherited_stream(fd).ok()?),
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

pub(crate) struct Protected {
    socket: BufReader<UnixStream>,
    frame: Vec<u8>,
    source: Source,
    scope: Value,
}

impl Protected {
    pub(crate) fn is_current(&self) -> bool {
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
                _pid,
                _start_micros,
                ..
            } => crate::desktop_providers::codex::macos::handoff_peer(socket, _pid, _start_micros),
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
}

#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
mod report;
#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
pub(crate) use report::Expected;
