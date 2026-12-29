//! CL-742 end to end on the container host's channel stack: the shim front end on the
//! provider's stdio, one relay broker connection at a time behind it, and a supervisor
//! recheck before each dispatch. A channel outlives an operating error of a recheck and
//! a lost broker connection without a skipped check, and still ends when a recheck
//! latches a refusal. A connection that the broker ends without a refusal is replaced
//! before the next call (CL-791).
#![cfg(unix)]

use checklist_cli_container_relay::{
    ConversationTarget, RECHECK_BOUND, Refusal, Supervisor, Tools,
    broker::{Enrollment, Host, serve},
};
use checklist_cli_host::shim::{
    CallRefused,
    container::{ConnectionBroker, serve_channel},
};
use checklist_client::commands::mcp::channel::{
    BeforeDispatch, BrokerIo, BrokerReply, Disposition,
};
use serde_json::{Value, json};
use std::{
    cell::Cell,
    collections::BTreeSet,
    io,
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{
        AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, DuplexStream, duplex,
    },
    net::UnixStream,
    time::Instant,
};
use uuid::Uuid;

const ORIGIN: &str = "https://checklist.example.test";

/// A host whose supervisor rechecks answer from a list (then pass), and whose exchange
/// fails with an I/O error for the `broken` call IDs, like a broken broker connection, and
/// ends the connection after a timeout reply for the `closing` IDs, like a late dispatch
/// acknowledgment.
struct RecoveringHost {
    supervisor: Supervisor,
    runs: Arc<AtomicUsize>,
    broken: Vec<u64>,
    closing: Vec<u64>,
    proofs: Cell<usize>,
    enrollments: usize,
}

impl RecoveringHost {
    fn new(outcomes: Vec<Result<(), Refusal>>, broken: Vec<u64>) -> Self {
        let (runs, pending) = (
            Arc::new(AtomicUsize::new(0)),
            Mutex::new(outcomes.into_iter()),
        );
        let counted = Arc::clone(&runs);
        let supervisor = Supervisor::new(
            move || {
                counted.fetch_add(1, Ordering::SeqCst);
                let next = pending
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .next();
                next.unwrap_or(Ok(()))
            },
            RECHECK_BOUND,
            false,
        );
        Self {
            supervisor,
            runs,
            broken,
            closing: Vec::new(),
            proofs: Cell::new(0),
            enrollments: 0,
        }
    }
}

impl Host for RecoveringHost {
    type Session = Uuid;

    async fn recheck(&self) -> Result<(), Refusal> {
        self.supervisor.check().await
    }

    fn close(&self) {
        self.supervisor.close();
    }

    /// As the container host: only a latched refusal of the channel ends it.
    fn recovers(&self) -> bool {
        let state = self.supervisor.is_verified_nonblocking();
        !matches!(state, Err(refusal) if refusal != Refusal::Unavailable)
    }

    async fn conversation(&self, _: &Value) -> Result<ConversationTarget, Refusal> {
        self.proofs.set(self.proofs.get() + 1);
        Ok(ConversationTarget::root(Uuid::from_u128(742)))
    }

    fn can_release_checkout(&self, _: &mut Uuid) -> bool {
        true
    }

    fn held_conversations(&self, _: Instant) -> Option<BTreeSet<Uuid>> {
        None
    }

    fn git_capture_available(&self) -> bool {
        false
    }

    fn stored_catalog(&self) -> Tools {
        let shared: Arc<[Value]> = Arc::from(Vec::new());
        Tools {
            shared,
            ..Tools::default()
        }
    }

    async fn enroll(
        &mut self,
        target: &ConversationTarget,
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _: (&Value, Instant),
    ) -> io::Result<Enrollment<Uuid>> {
        self.enrollments += 1;
        let enrolled = (target.conversation, self.stored_catalog());
        Ok(BeforeDispatch::Finished(Ok(enrolled)))
    }

    async fn exchange(
        &mut self,
        _: &mut Uuid,
        _: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        _: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        let id = request["id"].as_u64().unwrap_or_default();
        if self.broken.contains(&id) {
            return Err(io::Error::other("simulated broken broker connection"));
        }
        if self.closing.contains(&id) {
            let timeout = json!({"code":-32000,"message":"Checklist broker request timed out before dispatch."});
            let reply = json!({"jsonrpc":"2.0","id":id,"error":timeout});
            return Ok(Some((reply, Disposition::Closing)));
        }
        let result = json!({"isError":false,"content":[{"type":"text","text":"{}"}]});
        let reply = json!({"jsonrpc":"2.0","id":request["id"],"result":result});
        Ok(Some((reply, Disposition::Continue)))
    }
}

struct TestBroker<'a>(&'a mut RecoveringHost);

impl ConnectionBroker for TestBroker<'_> {
    async fn serve(&mut self, stream: UnixStream) -> io::Result<bool> {
        let (read, mut write) = stream.into_split();
        let outcome = serve(self.0, ORIGIN, &mut BufReader::new(read), &mut write).await;
        match outcome {
            Err(_) if self.0.recovers() => Ok(true),
            ended => ended.map(|()| self.0.recovers()),
        }
    }
}

/// The container host's channel (`serve_channel`, as in `serve_io`): a new relay broker
/// connection for each pair that the front end takes, until the host no longer recovers.
async fn serve_host(
    host: &mut RecoveringHost,
    stdio: (DuplexStream, DuplexStream),
) -> io::Result<()> {
    let budget: (u32, CallRefused) = (60, Box::new(|_, _, _| ()));
    serve_channel((ORIGIN, false), budget, stdio, TestBroker(host)).await
}

/// The provider sends each call and reads its reply in turn, then closes its stdin; its
/// stdout stays open until the channel ended.
async fn calls(host: &mut RecoveringHost, ids: &[u64]) -> Vec<Value> {
    let ((mut stdin, input), (output, stdout)) = (duplex(64 * 1024), duplex(64 * 1024));
    let provider = async move {
        let mut stdout = BufReader::new(stdout);
        let mut replies = Vec::new();
        for id in ids {
            replies.push(call_and_read(&mut stdin, &mut stdout, *id).await);
        }
        (replies, stdout)
    };
    let ((replies, _stdout), outcome) = tokio::join!(provider, serve_host(host, (input, output)));
    outcome.unwrap();
    replies
}

/// Send one call on the provider's stdin and read its reply line, past any notices.
async fn call_and_read(
    stdin: &mut DuplexStream,
    stdout: &mut BufReader<DuplexStream>,
    id: u64,
) -> Value {
    let frame = format!("{}\n", call(id));
    stdin.write_all(frame.as_bytes()).await.unwrap();
    loop {
        let mut line = String::new();
        stdout.read_line(&mut line).await.unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        if reply.get("method").is_none() {
            return reply;
        }
    }
}

/// Read every reply line until the channel closes the provider's stdout.
async fn read_until_closed(stdout: DuplexStream) -> Vec<Value> {
    let mut lines = BufReader::new(stdout).lines();
    let mut seen = Vec::new();
    while let Some(line) = lines.next_line().await.unwrap() {
        seen.push(serde_json::from_str(&line).unwrap());
    }
    seen
}

fn call(id: u64) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"task_get","arguments":{}}})
}

fn served(reply: &Value, id: u64) -> bool {
    reply["id"] == id && reply["result"]["isError"] == false
}

/// A recheck that fails with an operating error refuses that call with `HOST_UNAVAILABLE`
/// and keeps the channel; the next call runs a fresh, passing recheck and is served.
/// Before CL-742 the supervisor latched the error and the broker closed the channel, so
/// the second call got no reply and the provider saw `Transport closed`.
#[tokio::test]
async fn a_transient_recheck_failure_refuses_one_call_and_keeps_the_channel() {
    let mut host = RecoveringHost::new(vec![Err(Refusal::Unavailable)], Vec::new());
    let seen = calls(&mut host, &[1, 2]).await;
    assert_eq!(seen[0]["id"], 1);
    assert!(
        seen[0].to_string().contains("HOST_UNAVAILABLE"),
        "{}",
        seen[0]
    );
    assert!(served(&seen[1], 2), "{}", seen[1]);
    assert!(host.recovers());
    assert!(
        host.runs.load(Ordering::SeqCst) >= 2,
        "the second call ran a fresh recheck"
    );
    assert_eq!(host.enrollments, 1);
}

/// A broken broker connection answers that call with `CHECKLIST_UNAVAILABLE`; the next
/// call reaches a new broker connection, which proves the conversation and enrolls it
/// again before dispatch. Before CL-742 the broken connection ended the channel.
#[tokio::test]
async fn a_lost_broker_connection_reconnects_and_proves_the_conversation_again() {
    let mut host = RecoveringHost::new(Vec::new(), vec![1]);
    let seen = calls(&mut host, &[1, 2]).await;
    assert_eq!(seen[0]["id"], 1);
    assert!(
        seen[0].to_string().contains("CHECKLIST_UNAVAILABLE"),
        "{}",
        seen[0]
    );
    assert!(served(&seen[1], 2), "{}", seen[1]);
    assert_eq!(host.enrollments, 2, "the new connection enrolled again");
    assert_eq!(host.proofs.get(), 2, "each call proved its conversation");
}

/// CL-791 (CL-742 review advice A2): a broker connection that ends after its reply without
/// a refusal (a late dispatch acknowledgment) is replaced before the next call, which a new
/// connection serves after it proved and enrolled the conversation again. Before the fix
/// that call met the closed pair once and got `CHECKLIST_UNAVAILABLE`.
#[tokio::test]
async fn a_call_after_a_close_without_a_refusal_reaches_a_new_connection_at_once() {
    let mut host = RecoveringHost::new(Vec::new(), Vec::new());
    host.closing = vec![1];
    let seen = calls(&mut host, &[1, 2, 3]).await;
    assert_eq!(
        (&seen[0]["id"], &seen[0]["error"]["code"]),
        (&json!(1), &json!(-32000))
    );
    assert!(served(&seen[1], 2), "{}", seen[1]);
    assert!(served(&seen[2], 3), "{}", seen[2]);
    assert!(host.recovers());
    assert_eq!(host.enrollments, 2, "the new connection enrolled again");
    assert_eq!(host.proofs.get(), 3, "each call proved its conversation");
}

/// A recheck that latches a refusal of the channel still closes it: the channel ends by
/// itself while the provider keeps its stdin open, no call is dispatched, and the provider
/// gets the refusal before the channel closes (the front end's closing grace).
#[tokio::test]
async fn a_latched_refusal_still_ends_the_channel() {
    let mut host = RecoveringHost::new(vec![Err(Refusal::ExtraHolder)], Vec::new());
    let ((mut client, input), (output, replies)) = (duplex(64 * 1024), duplex(64 * 1024));
    for id in [1, 2] {
        client
            .write_all(format!("{}\n", call(id)).as_bytes())
            .await
            .unwrap();
    }
    let read = read_until_closed(replies);
    let both = async { tokio::join!(read, serve_host(&mut host, (input, output))) };
    let (seen, outcome) = tokio::time::timeout(Duration::from_secs(10), both)
        .await
        .expect("the refused channel ended by itself");
    outcome.unwrap();
    let refusal = seen.first().expect("the refusal reached the provider");
    assert_eq!(refusal["id"], 1);
    assert!(refusal.to_string().contains("EXTRA_HOLDER"), "{refusal}");
    assert!(!seen.iter().any(|reply| served(reply, 2)), "{seen:?}");
    assert!(!host.recovers());
    assert_eq!((host.enrollments, host.proofs.get()), (0, 0));
    drop(client);
}
