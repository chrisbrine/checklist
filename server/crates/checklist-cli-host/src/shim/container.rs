//! The container host front end: the shim loop on a provider's own stdio pipes or sockets.
//!
//! The root container host runs this loop on the stdio that it received from the
//! container shim. The broker enrolls a conversation at its first call, so the
//! channel offers `service_info` until then and asks the provider to list the tools
//! again after that call.

use super::{Channel, Reconnect, serve_on};
use serde_json::Value;
use std::io;
use tokio::io::{AsyncRead, AsyncWrite};

impl Channel {
    /// A channel to the container broker over a stream that the host made itself.
    pub fn from_container_stream(socket: tokio::net::UnixStream, origin: &str) -> Self {
        let mut channel = Self::from_verified_stream(socket, origin);
        channel.resources = false;
        channel.refresh_on_call = true;
        channel
    }

    /// A `list_changed` notice is due: the catalog changed, or this is the first
    /// `tools/call` on a container channel. One notice covers both.
    pub(super) fn notice_due(&mut self, call: bool) -> bool {
        let first = call && std::mem::take(&mut self.refresh_on_call);
        let refresh = std::mem::take(&mut self.refresh_catalog);
        refresh || first
    }
}

/// Serve MCP on `input` and `output` in place of the process's own stdin and stdout.
pub async fn run_on(
    channel: Channel,
    tool_timeout_secs: u32,
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let reconnect = Reconnect::disabled();
    serve_on(Some(channel), tool_timeout_secs, reconnect, (input, output)).await
}

pub(super) fn is_call(request: &Result<Value, serde_json::Error>) -> bool {
    matches!(request, Ok(request) if request["method"] == "tools/call")
}
