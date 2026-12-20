//! A supervised shim that started before its machine host could admit it
//! connects again before a later request, at most once in `RETRY_SPACING`.
//! A container channel, whose broker runs in the host process, connects again
//! before the next request after it lost its broker connection (CL-742).

use super::{Channel, DISCONNECTED, StdioInput, unavailable};
use checklist_cli_skill_status::disconnected;
use checklist_client::commands::mcp::{channel::requested_write_id, unknown_outcome};
use serde_json::Value;
use std::{future::Future, io, pin::Pin, time::Duration};
use tokio::time::{Instant, timeout_at};

const RETRY_SPACING: Duration = Duration::from_secs(30);

type Attempt = Pin<Box<dyn Future<Output = io::Result<Option<Channel>>>>>;
type Connector = Box<dyn FnMut() -> Attempt>;

pub(super) struct Reconnect {
    connect: Option<Connector>,
    // The start-up connection counts as the first attempt.
    last_attempt: Instant,
    spacing: Duration,
}

impl Reconnect {
    pub(super) fn disabled() -> Self {
        Self {
            connect: None,
            last_attempt: Instant::now(),
            spacing: RETRY_SPACING,
        }
    }

    fn with(connect: Connector) -> Self {
        Self {
            connect: Some(connect),
            last_attempt: Instant::now(),
            spacing: RETRY_SPACING,
        }
    }

    /// An in-process broker hands out a new socket pair at once, so the shim connects
    /// again before the first request after a loss, with no spacing.
    pub(super) fn in_process(mut connect: impl FnMut() -> io::Result<Channel> + 'static) -> Self {
        let mut reconnect = Self::with(Box::new(move || {
            Box::pin(std::future::ready(connect().map(Some)))
        }));
        reconnect.spacing = Duration::ZERO;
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

/// Connect again if the channel is missing, then forward the request once.
pub(super) async fn route(
    channel: &mut Option<Channel>,
    reconnect: &mut Reconnect,
    request: &Value,
    deadline: Instant,
    input: Option<&mut StdioInput>,
) -> Option<Value> {
    reconnect.restore(channel, deadline).await;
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
}
