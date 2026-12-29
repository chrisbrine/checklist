//! Shim reconnect logic for supervised macOS shims and in-process container channels (CL-742, CL-791).
use super::{Channel, DISCONNECTED, StdioInput, unsent::unavailable};
use checklist_cli_skill_status::disconnected;
use checklist_client::commands::mcp::{channel::requested_write_id, unknown_outcome};
use serde_json::Value;
use std::{future::Future, io, os::fd::AsRawFd, pin::Pin, time::Duration};
use tokio::time::{Instant, timeout_at};

const RETRY_SPACING: Duration = Duration::from_secs(30);
type Attempt = Pin<Box<dyn Future<Output = io::Result<Option<Channel>>> + Send>>;
type Connector = Box<dyn FnMut() -> Attempt + Send>;

pub(super) struct Reconnect {
    connect: Option<Connector>,
    last_attempt: Instant,
    spacing: Duration,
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
    pub(super) fn in_process(
        mut connect: impl FnMut() -> io::Result<Channel> + Send + 'static,
    ) -> Self {
        let mut r = Self::with(Box::new(move || {
            Box::pin(std::future::ready(connect().map(Some)))
        }));
        r.spacing = Duration::ZERO;
        r.replace_closed = true;
        r
    }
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
    fn broker_closed(&self) -> bool {
        if !self.input.buffer().is_empty() {
            return true;
        }
        let fd = self.input.get_ref().as_ref().as_raw_fd();
        let mut byte = 0_u8;
        // SAFETY: `fd` is this channel's live socket; `MSG_PEEK` leaves buffered data intact.
        let n = unsafe {
            libc::recv(
                fd,
                (&raw mut byte).cast(),
                1,
                libc::MSG_PEEK | libc::MSG_DONTWAIT,
            )
        };
        let kind = (n < 0).then(|| io::Error::last_os_error().kind());
        !matches!(
            kind,
            Some(io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted)
        )
    }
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct StdioPolicy {
    pub(super) shared_proof: bool,
    pub(super) attachments: bool,
}
impl StdioPolicy {
    pub(super) fn of(channel: Option<&Channel>) -> Self {
        let mut policy = Self::default();
        policy.observe(channel);
        policy
    }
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
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::{io::BufReader, net::UnixStream};

    const ORIGIN: &str = "https://proof.test";

    async fn fixture_channel(connect: bool) -> io::Result<Option<Channel>> {
        if !connect {
            return Err(io::Error::other("fixture refusal"));
        }
        let (shim, _broker) = UnixStream::pair()?;
        Ok(Some(Channel::from_verified_stream(shim, ORIGIN)))
    }

    fn counting(results: Vec<bool>) -> (Reconnect, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = Arc::clone(&calls);
        let mut reconnect = Reconnect::with(Box::new(move || {
            let index = seen.fetch_add(1, Ordering::SeqCst);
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
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        reconnect.last_attempt -= RETRY_SPACING - Duration::from_secs(1);
        reconnect.restore(&mut channel, deadline()).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        reconnect.last_attempt -= Duration::from_secs(1);
        reconnect.restore(&mut channel, deadline()).await;
        assert_eq!(calls.load(Ordering::SeqCst), 2);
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
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        assert!(
            channel
                .as_ref()
                .is_some_and(|channel| channel.refresh_catalog)
        );
        reconnect.last_attempt -= RETRY_SPACING;
        reconnect.restore(&mut channel, deadline()).await;
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "a connected shim does not connect again"
        );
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
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "the lost call did not trigger a reconnect"
        );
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
