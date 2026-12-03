//! JSON-line framing and session renewal on the private broker channel.

use crate::commands::{BrokerBinding, Enrollment, Error, FRAME_BYTES, Machine};
use checklist_domain::identity::WorkspaceSetup;
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::{
    fs::File,
    io,
    pin::pin,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    sync::oneshot,
    time::{Instant, sleep_until, timeout, timeout_at},
};
use uuid::Uuid;

use super::{Mcp, rpc_error, tool_error, unknown_outcome};
use source::{broker_exchange, source_enabled};

mod frames;
mod setup;
mod source;
mod source_upload;

use setup::serve_setup;

pub use frames::{decode_frame, read_frame, read_frame_into, read_value, write_frame};

const REQUEST_BUDGET: Duration = Duration::from_secs(46);
const REFRESH_BUDGET: Duration = Duration::from_secs(4);
const FRAME_WRITE_BUDGET: Duration = Duration::from_secs(2);
const DEADLINE: &str = "broker_deadline_ms";

/// Convert the time left on the shim's monotonic cutoff to a same-host timestamp.
pub fn stamp_deadline(request: &mut Value, deadline: Instant) -> io::Result<()> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    request[DEADLINE] =
        json!(u64::try_from((now + remaining).as_millis()).map_err(io::Error::other)?);
    Ok(())
}

fn broker_deadline(request: &Value) -> Option<Instant> {
    let expiry = UNIX_EPOCH.checked_add(Duration::from_millis(request[DEADLINE].as_u64()?))?;
    let now = Instant::now();
    let remaining = expiry.duration_since(SystemTime::now()).ok()?;
    Some(now + remaining.min(REQUEST_BUDGET))
}

/// Serve a channel after the host verifies its peer and origin. The supervisor
/// must reconfirm the same binding for each attestation and supply its current
/// machine credentials when enrollment is needed.
pub async fn serve(
    machine: &mut Machine,
    binding: &BrokerBinding,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    serve_with_workspace(machine, binding, None, reader, writer, verify_binding).await
}

/// Only a native host which has proved the actual directory supplies it here.
pub async fn serve_with_workspace(
    machine: &mut Machine,
    binding: &BrokerBinding,
    verified_workspace: Option<&str>,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    serve_with_workspace_and_source(
        machine,
        binding,
        reader,
        writer,
        verify_binding,
        ChannelOptions {
            verified_workspace,
            source: None,
        },
    )
    .await
}

/// Source capture is supplied only by the Linux host after proving the launch.
pub trait SourceCapture: Send + Sync + 'static {
    fn stage(&self, paths: &[String], deadline: Instant) -> io::Result<(File, Value)>;
    fn verify_launch(&self) -> io::Result<()>;
    fn sign(&self, project: &str, command: Uuid, proof: &str, report: Value) -> io::Result<Value>;
}

pub struct ChannelOptions<'a> {
    pub verified_workspace: Option<&'a str>,
    pub source: Option<Arc<dyn SourceCapture>>,
}

pub async fn serve_with_workspace_and_source(
    machine: &mut Machine,
    binding: &BrokerBinding,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    mut verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    options: ChannelOptions<'_>,
) -> io::Result<()> {
    let verify = &mut verify_binding;
    let ChannelOptions {
        verified_workspace,
        source,
    } = options;
    let mut io = BrokerIo {
        reader,
        writer,
        buffer: Vec::new(),
    };
    let Some(mut enrolled) = io
        .enroll(machine, binding, verified_workspace, verify)
        .await?
    else {
        return Ok(());
    };
    // Setup may narrow the attested roles to worker for the new project.
    // Renew against the binding actually admitted on this channel.
    let binding = enrolled.binding.clone();
    let source = source.filter(|_| verified_workspace.is_some() && source_enabled(&binding));
    let mut refresh_at = refresh_deadline(&enrolled);
    let mut mcp = Mcp::new(enrolled.session.clone());
    let mut renewal = Renewal {
        machine,
        enrolled: &mut enrolled,
        binding: &binding,
        verify,
        at: &mut refresh_at,
    };

    while let Some(frame) = io.read(&mut mcp, &mut renewal).await? {
        let request = decode_frame(&frame)?;
        if request == cancel_request(&request["cancel_request_id"]) {
            // A cancellation can cross a reply that was already sent.
            continue;
        }
        let id = request["id"].clone();
        let replay = requested_write_id(&request);
        let Some(deadline) = broker_deadline(&request) else {
            io.reply(&request_timeout(id, replay)).await?;
            continue;
        };
        let window = RequestWindow {
            id,
            replay,
            deadline,
        };
        let Some((response, close)) = io
            .exchange(&mut mcp, &binding, source.as_ref(), request, window)
            .await?
        else {
            return Ok(());
        };
        io.reply(&response).await?;
        if close {
            // An acknowledgment may still be in flight.
            return Ok(());
        }
    }
    Ok(())
}

struct Renewal<'a, V> {
    machine: &'a mut Machine,
    enrolled: &'a mut Enrollment,
    binding: &'a BrokerBinding,
    verify: &'a mut V,
    at: &'a mut Instant,
}

impl<V: AsyncFnMut(bool) -> io::Result<Option<Value>>> Renewal<'_, V> {
    async fn refresh(&mut self, mcp: &mut Mcp) -> io::Result<()> {
        renew(self.machine, self.enrolled, self.binding, self.verify).await?;
        mcp.session = self.enrolled.session.clone();
        mcp.catalog.clear();
        *self.at = refresh_deadline(self.enrolled);
        Ok(())
    }
}

struct BrokerIo<'a, R, W> {
    reader: &'a mut R,
    writer: &'a mut W,
    buffer: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> BrokerIo<'_, R, W> {
    async fn enroll(
        &mut self,
        machine: &mut Machine,
        binding: &BrokerBinding,
        workspace: Option<&str>,
        verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    ) -> io::Result<Option<Enrollment>> {
        match (machine.enroll(binding).await, workspace) {
            (Ok(enrollment), _) => {
                self.reply(&json!({"ready":true})).await?;
                Ok(Some(enrollment))
            }
            (Err(Error::Http(StatusCode::FORBIDDEN)), Some(workspace_path)) => {
                let setup = WorkspaceSetup {
                    binding: binding.clone(),
                    workspace_path: workspace_path.into(),
                };
                timeout(FRAME_WRITE_BUDGET, verify(false)).await??;
                machine
                    .check_project_setup(&setup)
                    .await
                    .map_err(io::Error::other)?;
                self.reply(&json!({"ready":true})).await?;
                serve_setup(machine, &setup, self.reader, self.writer, verify).await
            }
            (Err(error), _) => Err(io::Error::other(error)),
        }
    }

    async fn read(
        &mut self,
        mcp: &mut Mcp,
        renewal: &mut Renewal<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> io::Result<Option<Vec<u8>>> {
        let mut next = pin!(read_frame_into(self.reader, FRAME_BYTES, &mut self.buffer));
        loop {
            tokio::select! {
                biased;
                _ = sleep_until(*renewal.at) => {
                    if let Err(error) = renewal.refresh(mcp).await {
                        eprintln!("Checklist conversation credential refresh failed: {error}");
                        if let Some(frame) = next.await? {
                            let request = decode_frame(&frame)?;
                            let response = refresh_failure(&request);
                            timeout(FRAME_WRITE_BUDGET, write_frame(self.writer, &response)).await??;
                        }
                        return Ok(None);
                    }
                }
                _frame = &mut next => return _frame,
            }
        }
    }

    async fn reply(&mut self, response: &Value) -> io::Result<()> {
        timeout(FRAME_WRITE_BUDGET, write_frame(self.writer, response)).await?
    }

    async fn exchange(
        &mut self,
        mcp: &mut Mcp,
        binding: &BrokerBinding,
        source: Option<&Arc<dyn SourceCapture>>,
        request: Value,
        window: RequestWindow,
    ) -> io::Result<Option<BrokerReply>> {
        let (announce, notice) = oneshot::channel();
        let (acknowledge, acknowledged) = oneshot::channel();
        let dispatch = async move |command| {
            announce.send(command).map_err(|_| Error::Network)?;
            acknowledged.await.map_err(|_| Error::Network)
        };
        let exchange = broker_exchange(mcp, binding, source, request, window.deadline, dispatch);
        let mut dispatch = DispatchExchange {
            window,
            notice,
            acknowledge: Some(acknowledge),
            announced: None,
        };
        let mut exchange = pin!(exchange);
        loop {
            tokio::select! {
                biased;
                _ = sleep_until(dispatch.window.deadline) => return Ok(Some(dispatch.timed_out())),
                _control = read_frame_into(self.reader, FRAME_BYTES, &mut self.buffer), if dispatch.acknowledge.is_some() => {
                    let Some(frame) = _control? else { return Ok(None); };
                    if let Some(reply) = dispatch.control(decode_frame(&frame)?)? {
                        return Ok(Some(reply));
                    }
                }
                _response = &mut exchange => return Ok(Some((_response, false))),
                _command = &mut dispatch.notice, if dispatch.announced.is_none() => {
                    let command = _command.map_err(io::Error::other)?;
                    let frame = json!({"id":dispatch.window.id,"dispatch_command_id":command});
                    timeout_at(dispatch.window.deadline, write_frame(self.writer, &frame)).await??;
                    dispatch.announced = Some(command);
                }
            }
        }
    }
}

struct RequestWindow {
    id: Value,
    replay: Option<Uuid>,
    deadline: Instant,
}

type BrokerReply = (Value, bool);

struct DispatchExchange {
    window: RequestWindow,
    notice: oneshot::Receiver<Option<Uuid>>,
    acknowledge: Option<oneshot::Sender<()>>,
    announced: Option<Option<Uuid>>,
}

impl DispatchExchange {
    fn timed_out(&self) -> BrokerReply {
        let confirmed = self.acknowledge.is_none();
        let command = if confirmed {
            self.announced.flatten()
        } else {
            None
        };
        let response = request_timeout(self.window.id.clone(), command.or(self.window.replay));
        (response, self.announced.is_some() && !confirmed)
    }

    fn control(&mut self, control: Value) -> io::Result<Option<BrokerReply>> {
        let id = &self.window.id;
        if control == cancel_request(id) {
            return Ok(Some((
                rpc_error(id.clone(), -32800, "Checklist request cancelled."),
                false,
            )));
        }
        let Some(command) = self.announced else {
            return Err(io::Error::other(
                "unexpected Checklist broker control frame",
            ));
        };
        if control != dispatch_acknowledgment(id, command) {
            return Err(io::Error::other("invalid Checklist broker acknowledgment"));
        }
        if Instant::now() >= self.window.deadline {
            return Ok(Some((
                request_timeout(id.clone(), self.window.replay),
                true,
            )));
        }
        // A socket write alone does not prove the shim saw the notice.
        let _ = self
            .acknowledge
            .take()
            .expect("acknowledgment still pending")
            .send(());
        Ok(None)
    }
}

fn setup_result(value: Value) -> Value {
    json!({"isError":false,"content":[{"type":"text","text":value.to_string()}],"structuredContent":value})
}

fn request_timeout(id: Value, command: Option<Uuid>) -> Value {
    if let Some(command) = command {
        return unknown_outcome(id, command);
    }
    rpc_error(
        id,
        -32000,
        "Checklist broker request timed out before dispatch.",
    )
}

fn refresh_deadline(enrolled: &Enrollment) -> Instant {
    let expires = Instant::from_std(enrolled.expires_at);
    let lead = (expires.saturating_duration_since(Instant::now()) / 2).min(Duration::from_secs(60));
    expires - lead
}

async fn renew(
    machine: &mut Machine,
    enrolled: &mut Enrollment,
    binding: &BrokerBinding,
    verify_binding: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
) -> io::Result<()> {
    timeout(FRAME_WRITE_BUDGET, verify_binding(false)).await??;
    match timeout(REFRESH_BUDGET, machine.refresh_session(enrolled, binding)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) if !error.uncertain() => Err(io::Error::other(error)),
        // A refresh response may have been lost after rotation. Use a fresh
        // attestation and enrollment. Never present the spent refresh again.
        _ => {
            timeout(REFRESH_BUDGET, async {
                let credentials = verify_binding(true).await?.ok_or_else(|| {
                    io::Error::other("supervisor did not supply current machine credentials")
                })?;
                machine
                    .recover_session(enrolled, binding, credentials)
                    .await
                    .map_err(io::Error::other)
            })
            .await??;
            Ok(())
        }
    }
}

fn refresh_failure(request: &Value) -> Value {
    let id = request["id"].clone();
    let message = "Checklist could not refresh this verified conversation.";
    if request["method"] != "tools/call" {
        return rpc_error(id, -32000, message);
    }
    if let Some(command) = requested_write_id(request) {
        return unknown_outcome(id, command);
    }
    tool_error(id, "SESSION_REFRESH_FAILED", message, None)
}

/// An explicit replay ID can still be reported if the channel breaks before
/// the broker responds. IDs used by receipt reads do not identify new writes.
pub fn requested_write_id(request: &Value) -> Option<Uuid> {
    if request["method"] != "tools/call" {
        return None;
    }
    let params = &request["params"];
    let name = params["name"].as_str()?;
    if receipt_read(name) {
        return None;
    }
    let argument = super::existing_id(params["arguments"].get("command_id")).ok()?;
    let meta = super::existing_id(params["_meta"].get(super::COMMAND_ID)).ok()?;
    match (argument, meta) {
        (Some(arg), Some(meta)) if arg != meta => None,
        (arg, meta) => arg.or(meta),
    }
}

pub(super) fn receipt_read(name: &str) -> bool {
    matches!(name, "command_status" | "operation_get" | "operation_wait")
}

pub fn cancel_request(id: &Value) -> Value {
    json!({"cancel_request_id":id})
}

pub fn dispatch_acknowledgment(id: &Value, command: Option<Uuid>) -> Value {
    json!({"id":id,"acknowledged_command_id":command})
}

/// A notice for a read carries a null command ID. It still fences cancellation.
pub fn dispatched_command(frame: &Value, id: &Value) -> io::Result<Option<Option<Uuid>>> {
    let Some(command) = frame.get("dispatch_command_id") else {
        return Ok(None);
    };
    if frame["id"] != *id {
        return Err(io::Error::other("wrong Checklist broker dispatch ID"));
    }
    if command.is_null() {
        return Ok(Some(None));
    }
    command
        .as_str()
        .and_then(|value| Uuid::parse_str(value).ok())
        .map(|command| Some(Some(command)))
        .ok_or_else(|| io::Error::other("invalid Checklist broker command ID"))
}
