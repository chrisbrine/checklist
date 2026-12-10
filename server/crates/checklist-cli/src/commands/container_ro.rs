//! Read-only container CLI transport over `/shared/run/checklist-host-ro.sock`.
//!
//! Sends two private Unix socket pairs as stdio to the container host's read-only listener,
//! exchanges MCP JSON-RPC frames on the client ends and reports host refusal codes cleanly.

use super::{
    Command,
    run::{add_project, check_wait, operation_request, parse_call_args},
};
use checklist_cli_container_host::{
    passing::send_stdio,
    shim::{self, READ_ONLY_SOCKET, Reply},
};
use checklist_client::commands::mcp::channel::{read_value, write_frame};
use serde_json::{Value, json};
use std::{
    io,
    os::{fd::AsFd, unix::net::UnixStream as StdUnixStream},
    path::Path,
    thread::JoinHandle,
    time::Duration,
};
use tokio::{io::BufReader, net::UnixStream, sync::oneshot};

const HOST_REPLY_WAIT: Duration = Duration::from_secs(2);

pub(super) fn available() -> bool {
    Path::new(READ_ONLY_SOCKET).exists()
}

pub(super) async fn run(command: Command) -> io::Result<Value> {
    let mut session = Session::open(Path::new(READ_ONLY_SOCKET))?;
    let outcome = dispatch(&mut session, command).await;
    session.close().await;
    outcome
}

struct Session {
    reader: Option<BufReader<UnixStream>>,
    writer: Option<UnixStream>,
    reply: Option<oneshot::Receiver<io::Result<Reply>>>,
    control: Option<JoinHandle<()>>,
}

impl Session {
    fn open(socket: &Path) -> io::Result<Self> {
        let control = StdUnixStream::connect(socket).map_err(|error| {
            let host = socket.display();
            io::Error::new(
                error.kind(),
                format!("Checklist read-only container host is not available at {host}: {error}"),
            )
        })?;
        let (req_client, req_host) = StdUnixStream::pair()?;
        let (rep_client, rep_host) = StdUnixStream::pair()?;
        req_client.set_nonblocking(true)?;
        rep_client.set_nonblocking(true)?;
        let writer = UnixStream::from_std(req_client)?;
        let reader = BufReader::new(UnixStream::from_std(rep_client)?);
        if let Err(send_err) = send_stdio(&control, req_host.as_fd(), rep_host.as_fd()) {
            return Err(refusal_or(shim::wait(&control), send_err));
        }
        let (tx, rx) = oneshot::channel();
        let handle = std::thread::Builder::new()
            .name("checklist-ro-control".into())
            .spawn(move || {
                let outcome = shim::wait(&control);
                drop((req_host, rep_host));
                let _ = tx.send(outcome);
            })?;
        Ok(Self {
            reader: Some(reader),
            writer: Some(writer),
            reply: Some(rx),
            control: Some(handle),
        })
    }

    async fn exchange(&mut self, id: u64, method: &str, params: Value) -> io::Result<Value> {
        let request = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        let writer = self.writer.as_mut().ok_or_else(closed)?;
        if let Err(error) = write_frame(writer, &request).await {
            return Err(self.host_error(error).await);
        }
        let mut reply = self.read_frame().await?;
        while reply["id"] != json!(id) {
            reply = self.read_frame().await?;
        }
        extract_result(reply)
    }

    async fn read_frame(&mut self) -> io::Result<Value> {
        let reader = self.reader.as_mut().ok_or_else(closed)?;
        match read_value(reader).await {
            Ok(reply) => Ok(reply),
            Err(error) => Err(self.host_error(error).await),
        }
    }

    async fn call(&mut self, id: u64, name: &str, args: Value) -> io::Result<Value> {
        self.exchange(id, "tools/call", json!({"name":name,"arguments":args}))
            .await
    }

    async fn host_error(&mut self, fallback: io::Error) -> io::Error {
        // Close client ends first so the host sees EOF and finishes `serve()` before we
        // wait for the control reply line; bound the wait so a wedged host cannot hang.
        self.reader.take();
        self.writer.take();
        let Some(rx) = self.reply.take() else {
            return fallback;
        };
        if let Ok(Ok(outcome)) = tokio::time::timeout(HOST_REPLY_WAIT, rx).await {
            return refusal_or(outcome, fallback);
        }
        self.control.take();
        fallback
    }

    async fn close(mut self) {
        self.reader.take();
        self.writer.take();
        if let Some(rx) = self.reply.take()
            && tokio::time::timeout(HOST_REPLY_WAIT, rx).await.is_err()
        {
            self.control.take();
        }
        if let Some(handle) = self.control.take() {
            let _ = tokio::task::spawn_blocking(move || handle.join()).await;
        }
    }
}

fn extract_result(mut reply: Value) -> io::Result<Value> {
    if let Some(result) = reply.get_mut("result") {
        return Ok(result.take());
    }
    let message = reply["error"]["message"]
        .as_str()
        .unwrap_or("Checklist returned an MCP protocol error");
    Err(io::Error::other(message.to_owned()))
}

fn refusal_or(outcome: io::Result<Reply>, fallback: io::Error) -> io::Error {
    match outcome {
        Ok(Reply::Refused(code)) => io::Error::other(format!(
            "Checklist container host refused this read-only CLI channel: {code}"
        )),
        Ok(Reply::Upgrade(_)) => io::Error::other("unexpected shim upgrade on a read-only channel"),
        Err(error) => error,
        Ok(Reply::Admitted) => fallback,
    }
}

async fn dispatch(session: &mut Session, command: Command) -> io::Result<Value> {
    match command {
        Command::Connect => session.call(1, "service_info", json!({})).await,
        Command::Tools => list_tools(session).await,
        Command::Status {
            command_id,
            project_id,
        } => {
            let mut args = json!({"command_id":command_id});
            add_project(&mut args, project_id.as_deref());
            session.call(1, "command_status", args).await
        }
        Command::Operation {
            operation_id,
            project_id,
            wait,
        } => {
            let (name, args) =
                operation_request(&operation_id, project_id.as_deref(), check_wait(wait)?);
            session.call(1, name, args).await
        }
        Command::Call {
            name,
            arguments,
            wait,
        } => {
            let (args, _) = parse_call_args(&arguments, wait)?;
            session.call(1, &name, args).await
        }
        _ => unreachable!("command is handled outside the conversation channel"),
    }
}

fn closed() -> io::Error {
    io::Error::new(
        io::ErrorKind::BrokenPipe,
        "Checklist read-only CLI channel is closed",
    )
}

async fn list_tools(session: &mut Session) -> io::Result<Value> {
    let listed = session.exchange(1, "tools/list", json!({})).await?;
    if listed["tools"].as_array().map_or(0, Vec::len) > 1 {
        return Ok(listed);
    }
    let info = session.call(2, "service_info", json!({})).await?;
    if info["isError"] == true {
        return Ok(info);
    }
    session.exchange(3, "tools/list", json!({})).await
}
