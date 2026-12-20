//! The container host front end: the shim loop on a provider's own stdio pipes or sockets.
//!
//! The root container host runs this loop on the stdio that it received from the
//! container shim. The broker enrolls a conversation at its first call, so the
//! channel offers `service_info` until then and asks the provider to list the tools
//! again after each reply that the broker marks because the listed tools changed.
//!
//! A container channel needs no `initialize`. The shim connects again with the same
//! stdio after a host restart, and the provider finished its `initialize` with the
//! earlier host. The kernel admission of each connection is the proof, not the MCP
//! handshake, so a new and a reconnected shim get the same service.
//!
//! The front end reaches its broker over a socket pair in the same process. After an
//! exchange that lost the broker (a reply that did not come in time, or a broken pair),
//! the front end drops the pair, answers that call with `CHECKLIST_UNAVAILABLE` (or the
//! unknown outcome of a dispatched write), and asks `connect` for a new pair before the
//! next call (CL-742). The broker rechecks the channel and proves the conversation again
//! on the new pair before any dispatch, so the stdio stays open without a skipped check.

pub mod control;

use super::{Channel, Reconnect, Request, ServeMode, serve_on};
use checklist_client::commands::mcp::channel::{ATTACHMENT_BUDGET, attachment_byte_call};
use checklist_client::commands::mcp::take_catalog_mark;
use serde_json::Value;
use std::{io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    net::UnixStream,
    sync::mpsc::{self, UnboundedReceiver},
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

    /// A `list_changed` notice follows a catalog change, a reply that the broker marked
    /// (the shim strips the mark), or the first successful call on a broker that never
    /// marks (the Mac broker in Local mode).
    pub(super) fn notice_due(&mut self, reply: Option<&mut Value>) -> bool {
        let Some(reply) = reply else {
            return std::mem::take(&mut self.refresh_catalog);
        };
        // Of the replies, only a `tools/call` result has `content`.
        let successful_call =
            reply["result"]["content"].is_array() && reply["result"]["isError"] != true;
        let marked = take_catalog_mark(reply);
        // A broker that marks decides every notice, so its first mark ends the fallback.
        let first = (successful_call || marked) && std::mem::take(&mut self.refresh_on_call);
        std::mem::take(&mut self.refresh_catalog) || marked || first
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
        ServeMode::ContainerHost,
    )
    .await
}

/// Make a new broker connection for a container channel (see the module notes).
pub type Connect = Box<dyn FnMut() -> io::Result<Channel>>;

/// A connector whose every connection is a new socket pair in this process. The broker
/// end of each pair goes to the returned receiver, in order.
pub fn socket_pairs(origin: &str, shared_codex: bool) -> (Connect, UnboundedReceiver<UnixStream>) {
    let (brokers, receiver) = mpsc::unbounded_channel();
    let origin = origin.to_owned();
    let connect: Connect = Box::new(move || {
        let (front, back) = UnixStream::pair()?;
        brokers
            .send(back)
            .map_err(|_| io::Error::other("the Checklist container broker ended"))?;
        Ok(Channel::from_container_stream(front, &origin, shared_codex))
    });
    (connect, receiver)
}

/// Serve the broker end of each connection in turn with `serve`, which returns whether
/// the channel may go on with a new connection. Only the newest waiting connection is
/// served: the front end dropped each older one before it asked for a new pair.
pub async fn serve_connections(
    mut connections: UnboundedReceiver<UnixStream>,
    mut serve: impl AsyncFnMut(UnixStream) -> io::Result<bool>,
) -> io::Result<()> {
    while let Some(mut connection) = connections.recv().await {
        while let Ok(newer) = connections.try_recv() {
            connection = newer;
        }
        if !serve(connection).await? {
            break;
        }
    }
    Ok(())
}

/// Serve MCP on `input` and `output` in place of the process's own stdin and stdout,
/// with the first broker connection from `connect` and a new one after a lost exchange.
/// The client may skip `initialize` (see the module notes).
pub async fn run_on(
    mut connect: Connect,
    tool_timeout_secs: u32,
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let channel = connect()?;
    let reconnect = Reconnect::in_process(connect);
    let stdio = (input, output);
    let mode = ServeMode::ContainerHost;
    serve_on(Some(channel), tool_timeout_secs, reconnect, stdio, mode).await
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
