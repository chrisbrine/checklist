//! The container host front end: the shim loop on a provider's own stdio pipes or sockets.
//!
//! The root container host runs this loop on the stdio that it received from the
//! container shim. The broker enrolls a conversation at its first call, so the
//! channel offers `service_info` until then and asks the provider to list the tools
//! again after the first successful call.
//!
//! A container channel needs no `initialize`. The shim connects again with the same
//! stdio after a host restart, and the provider finished its `initialize` with the
//! earlier host. The kernel admission of each connection is the proof, not the MCP
//! handshake, so a new and a reconnected shim get the same service.

pub mod control;

use super::{Channel, Reconnect, Request, ServeMode, StdioInput, serve_on};
use checklist_client::commands::mcp::channel::{ATTACHMENT_BUDGET, attachment_byte_call};
use serde_json::Value;
use std::{collections::VecDeque, io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    time::Instant,
};

impl Channel {
    /// A channel to the container broker over a stream that the host made itself.
    pub fn from_container_stream(
        socket: tokio::net::UnixStream,
        origin: &str,
        shared_codex: bool,
    ) -> Self {
        let mut channel = Self::from_verified_stream(socket, origin);
        channel.resources = false;
        channel.refresh_on_call = true;
        channel.shared_proof = shared_codex;
        channel
    }

    /// A `list_changed` notice follows a catalog change or the first successful call.
    pub(super) fn notice_due(&mut self, call: bool, reply: Option<&Value>) -> bool {
        let successful_call = call
            && reply.is_some_and(|reply| {
                reply["result"].is_object() && reply["result"]["isError"] != true
            });
        let first = successful_call && std::mem::take(&mut self.refresh_on_call);
        let refresh = std::mem::take(&mut self.refresh_catalog);
        refresh || first
    }
}

/// Complete threadless discovery with only the local connection diagnostic.
pub async fn run_diagnostics_on(
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    serve_on(
        None,
        super::DEFAULT_TIMEOUT,
        Reconnect::disabled(),
        (input, output),
        ServeMode {
            initialized: true,
            local_skills: false,
        },
    )
    .await
}

/// Serve MCP on `input` and `output` in place of the process's own stdin and stdout.
/// The client may skip `initialize` (see the module notes).
pub async fn run_on(
    channel: Channel,
    tool_timeout_secs: u32,
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let reconnect = Reconnect::disabled();
    let stdio = (input, output);
    let mode = ServeMode {
        initialized: true,
        local_skills: false,
    };
    serve_on(Some(channel), tool_timeout_secs, reconnect, stdio, mode).await
}

impl StdioInput {
    pub(super) fn new(
        reader: impl AsyncRead + Unpin + Send + 'static,
        tool_timeout_secs: u32,
        channel: Option<&Channel>,
        local_skills: bool,
    ) -> Self {
        Self {
            reader: BufReader::new(Box::new(reader)),
            buffer: Vec::new(),
            budget: Duration::from_secs(tool_timeout_secs.into()),
            queued: VecDeque::new(),
            queued_bytes: 0,
            shared_proof: channel.is_some_and(|channel| channel.shared_proof),
            local_skills,
        }
    }
}

pub(super) fn is_call(request: &Result<Value, serde_json::Error>) -> bool {
    matches!(request, Ok(request) if request["method"] == "tools/call")
}

pub(super) fn attachment_deadline(
    channel: Option<&Channel>,
    request: &Request,
    budget: Duration,
) -> Instant {
    if channel.is_some_and(|channel| !channel.resources)
        && request.value.as_ref().is_ok_and(attachment_byte_call)
    {
        request.deadline + ATTACHMENT_BUDGET.saturating_sub(budget)
    } else {
        request.deadline
    }
}
