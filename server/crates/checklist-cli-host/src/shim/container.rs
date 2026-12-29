//! Container host front end: shim loop on provider stdio over in-process broker socket pairs.
//! Drops broken pairs, answers lost calls, requests a new pair before the next call (CL-742),
//! and holds proof-pending calls while other calls proceed (`proof_wait`, CL-820).

#[cfg(unix)]
pub mod control;

use super::{
    CallRefused, Channel, Reconnect, Request, ServeMode, StdioPolicy, serve_on,
    stream::{LocalStream, stream_pair},
    to_stderr,
};
use checklist_client::commands::{
    ParsedIntegrationStdin, channel_verification_error,
    mcp::{
        channel::{ATTACHMENT_BUDGET, attachment_byte_call},
        take_catalog_mark,
    },
};
use serde_json::Value;
#[cfg(unix)]
use std::path::Path;
use std::{io, pin::pin, time::Duration};
#[cfg(unix)]
use tokio::net::UnixListener;
use tokio::{
    io::{AsyncRead, AsyncWrite},
    sync::{
        mpsc::{self, UnboundedReceiver},
        watch,
    },
    time::{Instant, timeout},
};

const CLOSING_GRACE: Duration = Duration::from_secs(1);

impl Channel {
    /// A channel to the container broker over a stream that the host made itself.
    pub fn from_container_stream(socket: LocalStream, origin: &str, shared_codex: bool) -> Self {
        let mut channel = Self::from_verified_stream(socket, origin);
        channel.resources = false;
        channel.refresh_on_call = true;
        channel.shared_proof = shared_codex;
        channel
    }

    pub(super) fn notice_due(&mut self, reply: Option<&mut Value>) -> bool {
        let Some(reply) = reply else {
            return std::mem::take(&mut self.refresh_catalog);
        };
        let ok_call = reply["result"]["content"].is_array() && reply["result"]["isError"] != true;
        let marked = take_catalog_mark(reply);
        let first = (ok_call || marked) && std::mem::take(&mut self.refresh_on_call);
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
        ServeMode::ContainerHost(to_stderr()),
    )
    .await
}

/// Broker-side handler for one in-process socket pair at a time (`serve_channel`).
pub trait ConnectionBroker {
    fn serve(&mut self, connection: LocalStream) -> impl Future<Output = io::Result<bool>>;
}

/// Serve a container channel on the provider's stdio with in-process broker socket pairs.
pub async fn serve_channel(
    (origin, shared_codex): (&str, bool),
    (tool_timeout_secs, refused): (u32, CallRefused),
    (input, output): (
        impl AsyncRead + Unpin + Send + 'static,
        impl AsyncWrite + Unpin,
    ),
    mut broker: impl ConnectionBroker,
) -> io::Result<()> {
    let (connect, connections) = socket_pairs(origin, shared_codex);
    let mut front_end = pin!(run_on(connect, (tool_timeout_secs, refused), input, output));
    let back_end = serve_broker_connections(connections, &mut broker);
    tokio::select! {
        _front = &mut front_end => _front,
        _back = back_end => {
            let _ = timeout(CLOSING_GRACE, front_end).await;
            _back
        }
    }
}

async fn serve_broker_connections(
    mut connections: UnboundedReceiver<LocalStream>,
    broker: &mut impl ConnectionBroker,
) -> io::Result<()> {
    while let Some(mut connection) = connections.recv().await {
        while let Ok(newer) = connections.try_recv() {
            connection = newer;
        }
        if !broker.serve(connection).await? {
            break;
        }
    }
    Ok(())
}

/// Build the shared bounded multi-threaded Tokio runtime for a container host process.
pub fn build_host_runtime(max_blocking_threads: usize) -> io::Result<tokio::runtime::Runtime> {
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(2, 8));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(max_blocking_threads)
        .thread_name("checklist-host")
        .enable_all()
        .build()
}

/// Bind a world-writable Unix listener socket after removing any stale socket at `path`.
#[cfg(unix)]
pub fn bind_world_unix_listener(path: &Path) -> io::Result<UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_socket()) {
        std::fs::remove_file(path)?;
    }
    let listener = std::os::unix::net::UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666))?;
    listener.set_nonblocking(true)?;
    UnixListener::from_std(listener)
}

/// Whether `error` indicates a normal client disconnect on a recoverable channel.
pub fn client_left(error: &io::Error, recovers: bool) -> bool {
    use io::ErrorKind::{BrokenPipe, ConnectionReset, UnexpectedEof};
    recovers && matches!(error.kind(), BrokenPipe | ConnectionReset | UnexpectedEof)
}

/// Execute one integration-stdin request against a watched live session, verifying twice.
pub async fn run_live_session<S, St, FV, F1, F2>(
    live: &watch::Receiver<S>,
    request: Value,
    verify: &mut impl FnMut() -> FV,
    mut stage: impl FnMut(ParsedIntegrationStdin, S) -> F1,
    mut submit: impl FnMut(St, S) -> F2,
) -> Value
where
    S: Clone,
    FV: Future<Output = io::Result<()>>,
    F1: Future<Output = Result<St, Value>>,
    F2: Future<Output = Value>,
{
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let parsed = match ParsedIntegrationStdin::parse(request) {
        Ok(p) => p,
        Err(r) => return r,
    };
    if let Err(err) = verify().await {
        return channel_verification_error(parsed.into_id(), &err.to_string());
    }
    let session = live.borrow().clone();
    let staged = match stage(parsed, session).await {
        Ok(st) => st,
        Err(r) => return r,
    };
    if let Err(err) = verify().await {
        return channel_verification_error(id, &err.to_string());
    }
    let session = live.borrow().clone();
    submit(staged, session).await
}

pub(super) type Connect = Box<dyn FnMut() -> io::Result<Channel> + Send>;

pub(super) fn socket_pairs(
    origin: &str,
    shared_codex: bool,
) -> (Connect, UnboundedReceiver<LocalStream>) {
    let (brokers, receiver) = mpsc::unbounded_channel();
    let origin = origin.to_owned();
    let connect: Connect = Box::new(move || {
        let (front, back) = stream_pair()?;
        brokers
            .send(back)
            .map_err(|_| io::Error::other("the Checklist container broker ended"))?;
        Ok(Channel::from_container_stream(front, &origin, shared_codex))
    });
    (connect, receiver)
}

#[cfg(test)]
pub(super) async fn serve_connections(
    mut connections: UnboundedReceiver<LocalStream>,
    mut serve: impl AsyncFnMut(LocalStream) -> io::Result<bool>,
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

pub(super) async fn run_on(
    mut connect: Connect,
    (tool_timeout_secs, refused): (u32, CallRefused),
    input: impl AsyncRead + Unpin + Send + 'static,
    output: impl AsyncWrite + Unpin,
) -> io::Result<()> {
    let channel = connect()?;
    let mode = ServeMode::ContainerHost(refused);
    serve_on(
        Some(channel),
        tool_timeout_secs,
        Reconnect::in_process(connect),
        (input, output),
        mode,
    )
    .await
}

pub(super) fn attachment_deadline(policy: StdioPolicy, req: &Request, budget: Duration) -> Instant {
    if policy.attachments && req.value.as_ref().is_ok_and(attachment_byte_call) {
        req.arrived + ATTACHMENT_BUDGET.max(budget)
    } else {
        req.arrived + budget
    }
}

#[cfg(test)]
mod live_session_tests {
    use super::run_live_session;
    use checklist_client::commands::INTEGRATION_STDIN_METHOD;
    use serde_json::{Value, json};
    use std::{future::ready, io, sync::Mutex};
    use tokio::sync::watch;

    fn req(id: i64) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":INTEGRATION_STDIN_METHOD,"params":{"action":"connect","provider_id":"gitea","secret_payload":"sample"}})
    }

    fn rec_stage(
        seen: &Mutex<Vec<(&'static str, String)>>,
        tx: &watch::Sender<String>,
        s: String,
    ) -> Result<(), Value> {
        seen.lock().unwrap().push(("stage", s));
        tx.send("token-v3".into()).unwrap();
        Ok(())
    }

    fn rec_submit(seen: &Mutex<Vec<(&'static str, String)>>, s: String) -> Value {
        seen.lock().unwrap().push(("submit", s));
        json!({"jsonrpc":"2.0","id":42,"result":{"ok":true}})
    }

    fn fail_second(calls: &mut usize) -> io::Result<()> {
        *calls += 1;
        (*calls != 2)
            .then_some(())
            .ok_or_else(|| io::Error::other("SESSION_CLOSED"))
    }

    #[tokio::test]
    async fn reads_fresh_bearer_session_and_aborts_on_verify_failure() {
        let (tx, rx) = watch::channel("token-v1".to_owned());
        let seen = Mutex::new(Vec::new());
        tx.send("token-v2".into()).unwrap();
        let (mut ok, mut calls) = (|| ready(Ok(())), 0usize);
        let st = |_, s| ready(rec_stage(&seen, &tx, s));
        let sub = |(), s| ready(rec_submit(&seen, s));
        let reply = run_live_session(&rx, req(42), &mut ok, st, sub).await;
        assert_eq!(reply["result"]["ok"], true);
        let want = [("stage", "token-v2".into()), ("submit", "token-v3".into())];
        assert_eq!(*seen.lock().unwrap(), want);
        let mut verify = || ready(fail_second(&mut calls));
        let bad = |(), _| ready(json!({"bad":true}));
        let aborted = run_live_session(&rx, req(7), &mut verify, |_, _| ready(Ok(())), bad).await;
        assert_eq!(aborted["id"], 7);
        assert_eq!(
            aborted["result"]["error"]["code"],
            "CHANNEL_VERIFICATION_FAILED"
        );
    }
}
