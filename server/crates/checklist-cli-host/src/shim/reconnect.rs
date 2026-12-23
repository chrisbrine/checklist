//! A supervised shim that started before its machine host could admit it
//! connects again before a later request, at most once in `RETRY_SPACING`.
//! A container channel, whose broker runs in the host process, connects again
//! before the next request after it lost its broker connection (CL-742), or after
//! its broker closed the connection behind a reply that it sent (CL-791).

use super::{Channel, DISCONNECTED, StdioInput, unsent::unavailable};
use checklist_cli_skill_status::disconnected;
use checklist_client::commands::mcp::{channel::requested_write_id, unknown_outcome};
use serde_json::Value;
use std::{future::Future, io, os::fd::AsRawFd, pin::Pin, time::Duration};
use tokio::time::{Instant, timeout_at};

const RETRY_SPACING: Duration = Duration::from_secs(30);

type Attempt = Pin<Box<dyn Future<Output = io::Result<Option<Channel>>>>>;
type Connector = Box<dyn FnMut() -> Attempt>;

pub(super) struct Reconnect {
    connect: Option<Connector>,
    // The start-up connection counts as the first attempt.
    last_attempt: Instant,
    spacing: Duration,
    /// Replace a channel whose broker closed it before the next request (CL-791).
    replace_closed: bool,
}

impl Reconnect {
    pub(super) fn disabled() -> Self {
        Self {
            connect: None,
            last_attempt: Instant::now(),
            spacing: RETRY_SPACING,
            replace_closed: false,
        }
    }

    fn with(connect: Connector) -> Self {
        Self {
            connect: Some(connect),
            last_attempt: Instant::now(),
            spacing: RETRY_SPACING,
            replace_closed: false,
        }
    }

    /// An in-process broker hands out a new socket pair at once, so the shim connects
    /// again before the first request after a loss, with no spacing. A broker that ends
    /// its connection after a reply without a refusal (a late dispatch acknowledgment)
    /// closes its end before that reply reaches the shim, so the shim replaces the closed
    /// pair before its next request instead of failing that request once (CL-791).
    pub(super) fn in_process(mut connect: impl FnMut() -> io::Result<Channel> + 'static) -> Self {
        let mut reconnect = Self::with(Box::new(move || {
            Box::pin(std::future::ready(connect().map(Some)))
        }));
        reconnect.spacing = Duration::ZERO;
        reconnect.replace_closed = true;
        reconnect
    }

    /// Only the macOS supervisor socket can admit a shim later. A shim that
    /// got its channel as an inherited descriptor has no socket to dial.
    pub(super) fn supervised(origin: &str, tool_timeout: u32) -> Self {
        if !cfg!(target_os = "macos") || std::env::var_os("CHECKLIST_BROKER_FD").is_some() {
            return Self::disabled();
        }
        let origin = origin.to_owned();
        Self::with(Box::new(move || {
            Box::pin(Channel::reconnect_supervised(origin.clone(), tool_timeout))
        }))
    }

    pub(super) fn enabled(&self) -> bool {
        self.connect.is_some()
    }

    async fn restore(&mut self, channel: &mut Option<Channel>, deadline: Instant) {
        if self.replace_closed && channel.as_ref().is_some_and(Channel::broker_closed) {
            eprintln!("Checklist broker closed the channel; connecting again");
            *channel = None;
        }
        let now = Instant::now();
        if channel.is_some() || now < self.last_attempt + self.spacing {
            return;
        }
        let Some(connect) = self.connect.as_mut() else {
            return;
        };
        self.last_attempt = now;
        match timeout_at(deadline, connect()).await {
            Ok(Ok(Some(mut restored))) => {
                eprintln!("Checklist broker connected again");
                restored.refresh_catalog = true;
                *channel = Some(restored);
            }
            Ok(Ok(None)) => {}
            Ok(Err(error)) => eprintln!("Checklist broker still unavailable: {error}"),
            Err(_) => eprintln!("Checklist broker reconnect timed out"),
        }
    }
}

impl Channel {
    /// The broker ended this connection between requests: its socket reads end of file
    /// or fails now. No frame is due between requests, so a buffered or stray frame also
    /// ends it. The check asks the kernel, not the runtime's cached readiness, peeks
    /// without taking a byte and never waits.
    fn broker_closed(&self) -> bool {
        if !self.input.buffer().is_empty() {
            return true;
        }
        let fd = self.input.get_ref().as_ref().as_raw_fd();
        let mut byte = 0_u8;
        // SAFETY: `fd` is this channel's socket, open while `self` is borrowed, and the
        // buffer is one writable byte; `MSG_PEEK` leaves any data in the socket.
        let peeked = unsafe {
            libc::recv(
                fd,
                (&raw mut byte).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        let kind = (peeked < 0).then(|| io::Error::last_os_error().kind());
        !matches!(
            kind,
            Some(io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
        )
    }

    /// Connect a running supervised shim again. It never execs, because the
    /// shim already answers its MCP client on this process's stdio.
    async fn reconnect_supervised(origin: String, tool_timeout: u32) -> io::Result<Option<Self>> {
        #[cfg(target_os = "macos")]
        {
            let (socket, mode) =
                super::supervised::connect_and_exec(&origin, tool_timeout, false).await?;
            Ok(Some(Self::from_supervised_stream(socket, &origin, mode)))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (origin, tool_timeout);
            Ok(None)
        }
    }
}

/// Connect again if the channel is missing, then forward the request once. A new channel
/// sets the stdio policy before the request is sent, so frames that arrive during this
/// exchange are decoded under it (CL-742).
pub(super) async fn route(
    channel: &mut Option<Channel>,
    reconnect: &mut Reconnect,
    request: &Value,
    deadline: Instant,
    mut input: Option<&mut StdioInput>,
) -> Option<Value> {
    reconnect.restore(channel, deadline).await;
    if let Some(stdio) = input.as_deref_mut() {
        stdio.policy.observe(channel.as_ref());
    }
    forward(channel, request, deadline, input).await
}

/// Send one request to the channel, or answer it without one. `route`
/// reconnects only before this step, so a dispatched request is never sent again.
async fn forward(
    channel: &mut Option<Channel>,
    request: &Value,
    deadline: Instant,
    input: Option<&mut StdioInput>,
) -> Option<Value> {
    let id = request["id"].clone();
    if let Some(broker) = channel {
        let (reply, connected) = match broker.exchange_until(request, deadline, input).await {
            Ok((reply, lost)) => (reply, !lost),
            Err(error) => (Some(unavailable(request, &error)), false),
        };
        if !connected {
            *channel = None;
        }
        return reply;
    }
    if let Some(command) = requested_write_id(request) {
        return Some(unknown_outcome(id, command));
    }
    let method = request["method"].as_str().unwrap_or("");
    let local_skills = input.as_deref().is_some_and(|stdio| stdio.local_skills);
    Some(disconnected(
        &id,
        method,
        &request["params"],
        local_skills,
        DISCONNECTED,
    ))
}

/// What the stdio side of a shim takes from its broker channel (CL-742): the raw-wire
/// `_meta.threadId` check of a shared channel and the attachment byte budget of a channel
/// without resources (a container channel). Both stay as they were while a lost channel
/// waits for its reconnect, and the reconnected channel refreshes them before its first
/// call is sent, so a reconnect never loosens the frame check or shortens an attachment
/// call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StdioPolicy {
    /// Decode each stdio frame with the shared channel's raw duplicate-thread check.
    pub(super) shared_proof: bool,
    /// Give attachment byte calls the attachment budget instead of the tool timeout.
    pub(super) attachments: bool,
}

impl StdioPolicy {
    pub(super) fn of(channel: Option<&Channel>) -> Self {
        let mut policy = Self::default();
        policy.observe(channel);
        policy
    }

    /// Take the policy of the connected channel; keep the last one while none is connected.
    pub(super) fn observe(&mut self, channel: Option<&Channel>) {
        if let Some(channel) = channel {
            self.shared_proof = channel.shared_proof;
            self.attachments = !channel.resources;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_client::commands::{
        FRAME_BYTES,
        mcp::channel::{decode_frame, read_frame_into, write_frame},
    };
    use serde_json::json;
    use std::{cell::Cell, rc::Rc};
    use tokio::{io::BufReader, net::UnixStream};

    const ORIGIN: &str = "https://proof.test";

    async fn fixture_channel(connect: bool) -> io::Result<Option<Channel>> {
        if !connect {
            return Err(io::Error::other("fixture refusal"));
        }
        let (shim, _broker) = UnixStream::pair()?;
        Ok(Some(Channel::from_verified_stream(shim, ORIGIN)))
    }

    fn counting(results: Vec<bool>) -> (Reconnect, Rc<Cell<usize>>) {
        let calls = Rc::new(Cell::new(0));
        let seen = calls.clone();
        let mut reconnect = Reconnect::with(Box::new(move || {
            let index = seen.get();
            seen.set(index + 1);
            Box::pin(fixture_channel(
                results.get(index).copied().unwrap_or(false),
            ))
        }));
        reconnect.last_attempt = Instant::now() - RETRY_SPACING;
        (reconnect, calls)
    }

    fn deadline() -> Instant {
        Instant::now() + Duration::from_secs(5)
    }

    #[tokio::test]
    async fn retries_are_spaced_by_thirty_seconds() {
        let (mut reconnect, calls) = counting(vec![false, false]);
        let mut channel = None;
        reconnect.restore(&mut channel, deadline()).await;
        reconnect.restore(&mut channel, deadline()).await;
        assert_eq!(calls.get(), 1);
        reconnect.last_attempt -= RETRY_SPACING - Duration::from_secs(1);
        reconnect.restore(&mut channel, deadline()).await;
        assert_eq!(calls.get(), 1);
        reconnect.last_attempt -= Duration::from_secs(1);
        reconnect.restore(&mut channel, deadline()).await;
        assert_eq!(calls.get(), 2);
        assert!(channel.is_none());
    }

    #[tokio::test]
    async fn success_after_a_failure_refreshes_the_catalog() {
        let (mut reconnect, calls) = counting(vec![false, true]);
        let mut channel = None;
        reconnect.restore(&mut channel, deadline()).await;
        assert!(channel.is_none());
        reconnect.last_attempt -= RETRY_SPACING;
        reconnect.restore(&mut channel, deadline()).await;
        assert_eq!(calls.get(), 2);
        assert!(
            channel
                .as_ref()
                .is_some_and(|channel| channel.refresh_catalog)
        );
        reconnect.last_attempt -= RETRY_SPACING;
        reconnect.restore(&mut channel, deadline()).await;
        assert_eq!(calls.get(), 2, "a connected shim does not connect again");
    }

    #[test]
    fn a_disconnected_shim_that_may_reconnect_advertises_list_changes() {
        let start = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
        for (reconnects, expected) in [(true, json!({"listChanged":true})), (false, json!({}))] {
            let reply =
                super::super::initialize(&start, json!(1), &mut false, None, reconnects).unwrap();
            assert_eq!(reply["result"]["capabilities"]["tools"], expected);
        }
    }

    /// Accept the hello, read one request, then drop the connection.
    async fn broker_reads_one_request(broker: UnixStream) -> Value {
        let mut broker = BufReader::new(broker);
        let mut buffer = Vec::new();
        let hello = read_frame_into(&mut broker, FRAME_BYTES, &mut buffer).await;
        assert_eq!(
            decode_frame(&hello.unwrap().unwrap()).unwrap(),
            json!({"origin":ORIGIN})
        );
        write_frame(broker.get_mut(), &json!({"ready":true}))
            .await
            .unwrap();
        let request = read_frame_into(&mut broker, FRAME_BYTES, &mut buffer).await;
        decode_frame(&request.unwrap().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_dispatched_call_is_never_sent_again() {
        let (mut reconnect, calls) = counting(vec![true]);
        let (shim, broker) = UnixStream::pair().unwrap();
        let mut channel = Some(Channel::from_verified_stream(shim, ORIGIN));
        let command = "00000000-0000-4000-8000-00000000000a";
        let request = json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
            "name":"ticket_note_add","arguments":{"command_id":command}}});
        let (reply, sent) = tokio::join!(
            route(&mut channel, &mut reconnect, &request, deadline(), None),
            broker_reads_one_request(broker),
        );
        assert_eq!(sent["id"], 7);
        let reply = reply.unwrap();
        assert_eq!(reply["result"]["structuredContent"]["command_id"], command);
        assert!(channel.is_none());
        assert_eq!(calls.get(), 0, "the lost call did not trigger a reconnect");
    }

    /// CL-791: an open, quiet broker end keeps the channel; a closed end or a stray frame
    /// between requests ends it.
    #[tokio::test]
    async fn only_a_closed_or_stray_broker_end_ends_the_channel() {
        let (shim, broker) = UnixStream::pair().unwrap();
        let channel = Channel::from_verified_stream(shim, ORIGIN);
        assert!(!channel.broker_closed(), "an open, quiet broker end");
        drop(broker);
        assert!(channel.broker_closed(), "a closed broker end");
        let (shim, broker) = UnixStream::pair().unwrap();
        let channel = Channel::from_verified_stream(shim, ORIGIN);
        assert_eq!(broker.try_write(b"{}\n").unwrap(), 3);
        assert!(channel.broker_closed(), "a stray frame between requests");
        assert!(
            channel.broker_closed(),
            "the peek left the frame in the socket"
        );
    }

    #[tokio::test]
    async fn a_lost_channel_keeps_the_policy_until_a_new_channel_refreshes_it() {
        let (shared, _broker) = UnixStream::pair().unwrap();
        let shared = Channel::from_container_stream(shared, ORIGIN, true);
        let (local, _peer) = UnixStream::pair().unwrap();
        let local = Channel::from_verified_stream(local, ORIGIN);
        let mut policy = StdioPolicy::of(Some(&shared));
        let container = StdioPolicy {
            shared_proof: true,
            attachments: true,
        };
        assert_eq!(policy, container);
        policy.observe(None);
        assert_eq!(policy, container, "a lost channel keeps its policy");
        policy.observe(Some(&local));
        assert_eq!(policy, StdioPolicy::default());
        assert_eq!(StdioPolicy::of(None), StdioPolicy::default());
    }
}
