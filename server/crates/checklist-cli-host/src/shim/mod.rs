pub mod container;
#[cfg(test)]
mod container_tests;
mod pending_channel;
mod reconnect;
#[cfg(target_os = "macos")]
pub mod supervised;

use checklist_client::commands::{
    FRAME_BYTES,
    mcp::{
        MAX_MCP_REQUEST_BYTES, PROTOCOL,
        channel::{
            cancel_request, decode_frame, dispatch_acknowledgment, dispatched_command,
            read_frame_into, requested_write_id, stamp_deadline, write_frame,
        },
        rpc_error, tool_error, unknown_outcome,
    },
};
use pending_channel::listen;
use reconnect::Reconnect;
use serde_json::{Value, json};
use std::{collections::VecDeque, io, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    net::unix::{OwnedReadHalf, OwnedWriteHalf},
    time::{Instant, timeout_at},
};
use uuid::Uuid;

pub const DEFAULT_TIMEOUT: u32 = 60;
const REPLY_MARGIN: Duration = Duration::from_secs(1);
const STDOUT_MARGIN: Duration = Duration::from_millis(250);
const MAX_QUEUED: usize = 16;
const INSTRUCTIONS: &str = "Checklist coordinates project-scoped work and agent communication. Use only discovered tools. For message_send, provide exactly recipient={\"kind\":\"session\",\"session_id\":\"<verified scoped session>\"} or omit recipient for the ticket's current handlers. Verify returned deliveries for the intended session. A queued delivery does not establish acknowledgment. In Claude, until Checklist links this conversation, it offers only checklist_conversation_proof. Checklist then sends this conversation a message named \"Checklist\" with a one-time sealed challenge. Call checklist_conversation_proof at once with that exact value. The value goes back only to Checklist on this machine.";
const DISCONNECTED: &str =
    "Checklist needs a verified conversation channel from its trusted machine host.";

pub struct Channel {
    input: BufReader<OwnedReadHalf>,
    output: OwnedWriteHalf,
    origin: String,
    buffer: Vec<u8>,
    hello_sent: bool,
    ready: bool,
    pending_proof: bool,
    shared_proof: bool,
    resources: bool,
    refresh_catalog: bool,
    refresh_on_call: bool,
}

impl Channel {
    pub async fn supervised(origin: &str, tool_timeout: u32) -> io::Result<Option<Self>> {
        #[cfg(target_os = "macos")]
        if std::env::var_os("CHECKLIST_BROKER_FD").is_none() {
            let (socket, mode) = supervised::connect_and_exec(origin, tool_timeout, true).await?;
            return Ok(Some(Self::from_supervised_stream(socket, origin, mode)));
        }
        #[cfg(not(target_os = "macos"))]
        let _ = tool_timeout;
        Self::discover(origin)
    }

    #[cfg(target_os = "macos")]
    fn from_supervised_stream(
        socket: tokio::net::UnixStream,
        origin: &str,
        mode: supervised::Mode,
    ) -> Self {
        let mut channel = Self::from_verified_stream(socket, origin);
        channel.pending_proof = matches!(mode, supervised::Mode::Pending);
        channel.shared_proof = matches!(mode, supervised::Mode::Shared);
        channel.resources = !matches!(mode, supervised::Mode::Direct);
        channel
    }

    pub fn discover(origin: &str) -> io::Result<Option<Self>> {
        let Some(value) = std::env::var_os("CHECKLIST_BROKER_FD") else {
            return Ok(None);
        };
        let fd = value
            .to_str()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| io::Error::other("invalid Checklist broker descriptor"))?;
        let socket = crate::machine::broker_stream(fd)?;
        #[cfg(target_os = "macos")]
        supervised::verify_supervisor(&socket)?;
        Ok(Some(Self::from_verified_stream(socket, origin)))
    }

    /// Supply a channel after its caller verified the peer, or an explicitly
    /// injected synthetic transport. Discovery always performs native checks.
    pub fn from_verified_stream(socket: tokio::net::UnixStream, origin: &str) -> Self {
        let (input, output) = socket.into_split();
        Self {
            input: BufReader::new(input),
            output,
            origin: origin.to_owned(),
            buffer: Vec::new(),
            hello_sent: false,
            ready: false,
            pending_proof: false,
            shared_proof: false,
            resources: true,
            refresh_catalog: false,
            refresh_on_call: false,
        }
    }

    pub async fn exchange(&mut self, request: &Value) -> io::Result<Value> {
        let deadline = Instant::now() + Duration::from_secs(DEFAULT_TIMEOUT.into());
        let (reply, _) = self.exchange_until(request, deadline, None).await?;
        reply.ok_or_else(|| io::Error::other("Checklist call unexpectedly cancelled"))
    }

    async fn exchange_until(
        &mut self,
        request: &Value,
        deadline: Instant,
        mut stdio: Option<&mut StdioInput>,
    ) -> io::Result<(Option<Value>, bool)> {
        if self.pending_proof {
            return self
                .pending_exchange(request, deadline - STDOUT_MARGIN, stdio)
                .await;
        }
        let mut dispatched = None;
        let mut cancelled = false;
        let cutoff = deadline - REPLY_MARGIN;
        let reply = async {
            let id = &request["id"];
            if Instant::now() >= cutoff {
                return Ok(Some(timed_out(request)));
            }
            if !self.handshake(&mut stdio, id).await? {
                return Ok(None);
            }
            if Instant::now() >= cutoff {
                return Ok(Some(timed_out(request)));
            }
            let mut outgoing = request.clone();
            stamp_deadline(&mut outgoing, cutoff)?;
            write_frame(&mut self.output, &outgoing).await?;
            let mut response = tokio::select! {
                biased;
                _cancellation = listen(&mut stdio, Some(id)) => {
                    _cancellation?;
                    cancelled = true;
                    write_frame(&mut self.output, &cancel_request(id)).await?;
                    self.read().await?
                }
                _response = self.read() => _response?,
            };
            let notice = dispatched_command(&response, id)?;
            if let Some(command) = notice
                && !cancelled
            {
                self.acknowledge(id, command, cutoff, &mut dispatched)
                    .await?;
            }
            if notice.is_some() {
                response = self.read_dispatched(&mut stdio).await?;
            }
            if response["jsonrpc"] != "2.0"
                || response["id"] != *id
                || response.get("result").is_some() == response["error"].is_object()
            {
                return Err(io::Error::other("invalid Checklist broker response"));
            }
            Ok((!cancelled).then_some(response))
        };
        let reply = timeout_at(deadline - STDOUT_MARGIN, reply)
            .await
            .map_err(|_| io::Error::other("Checklist broker did not reply"))
            .and_then(|reply| reply);
        self.observe_shared_proof(request, &reply);
        exchange_outcome(request, reply, cancelled, dispatched)
    }

    async fn read_dispatched(&mut self, stdio: &mut Option<&mut StdioInput>) -> io::Result<Value> {
        tokio::select! {
            _stdin_error = listen(stdio, None) => {
                _stdin_error?;
                unreachable!("listening without a request ID cannot cancel");
            }
            _response = self.read() => _response,
        }
    }

    async fn handshake(
        &mut self,
        stdio: &mut Option<&mut StdioInput>,
        id: &Value,
    ) -> io::Result<bool> {
        if self.ready {
            return Ok(true);
        }
        if !self.hello_sent {
            write_frame(&mut self.output, &json!({"origin":self.origin})).await?;
            self.hello_sent = true;
        }
        let handshake = tokio::select! {
            biased;
            _cancellation = listen(stdio, Some(id)) => {
                _cancellation?;
                return Ok(false);
            }
            _ready = self.read() => _ready?,
        };
        if handshake != json!({"ready":true}) {
            return Err(io::Error::other("Checklist broker refused the channel"));
        }
        self.ready = true;
        Ok(true)
    }

    async fn acknowledge(
        &mut self,
        id: &Value,
        command: Option<Uuid>,
        cutoff: Instant,
        dispatched: &mut Option<Uuid>,
    ) -> io::Result<()> {
        if Instant::now() >= cutoff {
            return Err(io::Error::other(
                "Checklist broker dispatch notice arrived late",
            ));
        }
        // Once acknowledgment starts, the write may have committed.
        *dispatched = command;
        write_frame(&mut self.output, &dispatch_acknowledgment(id, command)).await
    }

    async fn read(&mut self) -> io::Result<Value> {
        let frame = read_frame_into(&mut self.input, FRAME_BYTES, &mut self.buffer)
            .await?
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::UnexpectedEof, "Checklist channel closed")
            })?;
        decode_frame(&frame)
    }
}

fn exchange_outcome(
    request: &Value,
    reply: io::Result<Option<Value>>,
    cancelled: bool,
    dispatched: Option<Uuid>,
) -> io::Result<(Option<Value>, bool)> {
    match reply {
        Ok(value) => Ok((value, false)),
        Err(error) if cancelled => {
            eprintln!("Checklist cancelled call lost its broker connection: {error}");
            Ok((None, true))
        }
        Err(error) => {
            let command = dispatched
                .or_else(|| requested_write_id(request))
                .ok_or(error)?;
            Ok((Some(unknown_outcome(request["id"].clone(), command)), true))
        }
    }
}

struct StdioInput {
    reader: BufReader<Box<dyn AsyncRead + Unpin + Send>>,
    buffer: Vec<u8>,
    budget: Duration,
    queued: VecDeque<Request>,
    queued_bytes: usize,
    shared_proof: bool,
}

struct Request {
    value: Result<Value, serde_json::Error>,
    deadline: Instant,
    bytes: usize,
}

pub async fn run(channel: Option<Channel>, tool_timeout_secs: u32) -> io::Result<()> {
    serve(channel, tool_timeout_secs, Reconnect::disabled()).await
}

/// Serve a `--supervised` shim. Without a channel from the machine host, the
/// shim connects again before a later request, at most once in 30 s.
pub async fn run_supervised(
    channel: Option<Channel>,
    origin: &str,
    tool_timeout_secs: u32,
) -> io::Result<()> {
    let reconnect = Reconnect::supervised(origin, tool_timeout_secs);
    serve(channel, tool_timeout_secs, reconnect).await
}

async fn serve(
    channel: Option<Channel>,
    tool_timeout_secs: u32,
    reconnect: Reconnect,
) -> io::Result<()> {
    let stdio = (tokio::io::stdin(), tokio::io::stdout());
    serve_on(channel, tool_timeout_secs, reconnect, stdio, false).await
}

async fn serve_on(
    mut channel: Option<Channel>,
    tool_timeout_secs: u32,
    mut reconnect: Reconnect,
    (reader, mut output): (
        impl AsyncRead + Unpin + Send + 'static,
        impl AsyncWrite + Unpin,
    ),
    mut initialized: bool,
) -> io::Result<()> {
    let mut input = StdioInput {
        reader: BufReader::new(Box::new(reader)),
        buffer: Vec::new(),
        budget: Duration::from_secs(tool_timeout_secs.into()),
        queued: VecDeque::new(),
        queued_bytes: 0,
        shared_proof: channel.as_ref().is_some_and(|channel| channel.shared_proof),
    };
    loop {
        let request = if let Some(request) = input.queued.pop_front() {
            input.queued_bytes -= request.bytes;
            request
        } else if let Some(request) = input.read().await? {
            request
        } else {
            return Ok(());
        };
        let deadline = container::attachment_deadline(channel.as_ref(), &request, input.budget);
        let call = container::is_call(&request.value);
        let reply = match request.value {
            Ok(request) => {
                handle(
                    &mut channel,
                    &mut initialized,
                    &request,
                    deadline,
                    &mut input,
                    &mut reconnect,
                )
                .await
            }
            Err(_) => Some(pending_channel::invalid_request(&mut channel)),
        };
        if let Some(reply) = &reply {
            timeout_at(deadline, write_frame(&mut output, reply)).await??;
        }
        if let Some(channel) = &mut channel
            && channel.notice_due(call, reply.as_ref())
        {
            let notice = json!({"jsonrpc":"2.0","method":"notifications/tools/list_changed"});
            timeout_at(deadline, write_frame(&mut output, &notice)).await??;
        }
        input.shared_proof = channel.as_ref().is_some_and(|channel| channel.shared_proof);
    }
}

async fn handle(
    channel: &mut Option<Channel>,
    initialized: &mut bool,
    request: &Value,
    deadline: Instant,
    input: &mut StdioInput,
    reconnect: &mut Reconnect,
) -> Option<Value> {
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request["method"].as_str().unwrap_or("");
    if request["jsonrpc"] != "2.0"
        || method.is_empty()
        || (request.get("id").is_some() && !(id.is_string() || id.is_i64() || id.is_u64()))
    {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    request.get("id")?;
    if method == "initialize" {
        return initialize(
            request,
            id,
            initialized,
            channel.as_ref(),
            reconnect.enabled(),
        );
    }
    if !*initialized
        && request["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] != PROTOCOL
    {
        return Some(rpc_error(id, -32002, "MCP connection has not initialized"));
    }
    if method == "ping" {
        return Some(json!({"jsonrpc":"2.0","id":id,"result":{}}));
    }
    if !matches!(
        method,
        "tools/list" | "tools/call" | "resources/list" | "resources/read"
    ) {
        return Some(rpc_error(id, -32601, "Method not found"));
    }
    reconnect::route(channel, reconnect, request, deadline, Some(input)).await
}

fn initialize(
    request: &Value,
    id: Value,
    initialized: &mut bool,
    channel: Option<&Channel>,
    reconnects: bool,
) -> Option<Value> {
    let Some(requested) = request["params"]["protocolVersion"].as_str() else {
        return Some(rpc_error(id, -32602, "Missing protocolVersion"));
    };
    let version = match requested {
        "2025-03-26" | "2025-11-25" | PROTOCOL => requested,
        _ => PROTOCOL,
    };
    *initialized = true;
    let instructions = if channel.is_some() {
        INSTRUCTIONS.to_owned()
    } else {
        format!("{INSTRUCTIONS} {DISCONNECTED}")
    };
    // A shim that may connect later tells the client to list its tools again then.
    let tools = if channel.map_or(reconnects, |channel| {
        channel.pending_proof || channel.shared_proof || channel.refresh_on_call
    }) {
        json!({"listChanged":true})
    } else {
        json!({})
    };
    let mut capabilities = json!({"tools":tools});
    if channel.is_none_or(|channel| channel.resources) {
        capabilities["resources"] = json!({});
    }
    Some(json!({"jsonrpc":"2.0","id":id,"result":{
        "protocolVersion":version,
        "serverInfo":{"name":"Checklist","version":env!("CARGO_PKG_VERSION")},
        "capabilities":capabilities,
        "instructions":instructions
    }}))
}

fn timed_out(request: &Value) -> Value {
    if let Some(command) = requested_write_id(request) {
        return unknown_outcome(request["id"].clone(), command);
    }
    let message = "Checklist request timed out before dispatch.";
    if request["method"] == "tools/call" {
        tool_error(
            request["id"].clone(),
            "CHECKLIST_UNAVAILABLE",
            message,
            None,
        )
    } else {
        rpc_error(request["id"].clone(), -32000, message)
    }
}

fn unavailable(request: &Value, error: &io::Error) -> Value {
    eprintln!("Checklist broker connection ended: {error}");
    let message = "Checklist broker connection ended before dispatch.";
    if request["method"] == "tools/call" {
        tool_error(
            request["id"].clone(),
            "CHECKLIST_UNAVAILABLE",
            message,
            None,
        )
    } else {
        rpc_error(request["id"].clone(), -32000, message)
    }
}

fn disconnected(id: &Value, method: &str, params: &Value) -> Value {
    let result = match method {
        "tools/list" => json!({"tools":[{
            "name":"service_info",
            "description":"Read limited Checklist connection status.",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}
        }]}),
        "resources/list" => json!({"resources":[{
            "uri":"checklist://service/status","name":"Checklist connection status","mimeType":"application/json"
        }]}),
        "resources/read" if params["uri"] == "checklist://service/status" => {
            let text = json!({"connected":false,"message":DISCONNECTED}).to_string();
            json!({"contents":[{"uri":params["uri"],"mimeType":"application/json","text":text}]})
        }
        "tools/call" if params["name"] == "service_info" => {
            let data = json!({"connected":false,"message":DISCONNECTED});
            json!({"isError":false,"content":[{"type":"text","text":data.to_string()}],"structuredContent":data})
        }
        "tools/call" => return tool_error(id.clone(), "BROKER_REQUIRED", DISCONNECTED, None),
        _ => return rpc_error(id.clone(), -32002, DISCONNECTED),
    };
    json!({"jsonrpc":"2.0","id":id,"result":result})
}
