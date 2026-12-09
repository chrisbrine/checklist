//! JSON-line framing and session renewal on the private broker channel.

use crate::commands::{BrokerBinding, Enrollment, Error, FRAME_BYTES, Machine};
use serde_json::{Value, json};
use std::{io, pin::pin, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufRead, AsyncWrite},
    sync::oneshot,
    time::{Instant, sleep_until, timeout, timeout_at},
};
use uuid::Uuid;

use super::{Mcp, rpc_error, tool_error, unknown_outcome};
use source::broker_exchange;
#[cfg(unix)]
mod attachment;
mod liveness;
mod local_asset;
mod proof;
pub use proof::{proof_acceptance, proof_catalog, serve_pending_proof, serve_proven_channel};
#[cfg(test)]
mod refresh_tests;
mod setup;
mod shared;
pub use shared::{BeforeDispatch, SharedEnrollment};
mod source;
mod source_operation;
mod source_upload;
pub use checklist_client_transport::StagedFile;
#[cfg(unix)]
pub use checklist_client_transport::attachment::{
    WORKSPACE_ATTACHMENT_PREFIX, is_workspace_attachment,
};
#[cfg(test)]
use checklist_client_transport::frames::refresh_frame;
use checklist_client_transport::frames::{RefreshRead, refresh_while_reading};
pub use checklist_client_transport::frames::{
    cancel_request, decode_frame, read_frame, read_frame_into, read_value, write_frame,
};
pub(crate) use liveness::LiveBinding;
pub(super) use local_asset::StageReceipts;
pub use proof::CONVERSATION_PROOF_TOOL;
pub(super) use source::PendingCapture;
pub use source::{ChannelOptions, SourceCapture};
pub(super) use source_operation::CaptureOperations;
const REFRESH_BUDGET: Duration = Duration::from_secs(4);
pub(super) const FRAME_WRITE_BUDGET: Duration = Duration::from_secs(2);
pub use checklist_client_transport::frames::{
    ATTACHMENT_BUDGET, attachment_byte_call, broker_deadline, stamp_deadline,
};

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

pub async fn serve_with_workspace_and_source(
    machine: &mut Machine,
    binding: &BrokerBinding,
    reader: &mut (impl AsyncBufRead + Unpin),
    writer: &mut (impl AsyncWrite + Unpin),
    mut verify_binding: impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    options: ChannelOptions<'_>,
) -> io::Result<()> {
    let verify = &mut verify_binding;
    let mut io = BrokerIo::new(reader, writer);
    let Some(enrolled) = io.enroll(machine, binding, &options, verify).await? else {
        return Ok(());
    };
    serve_admitted(machine, enrolled, &mut io, verify, options).await
}

async fn serve_admitted(
    machine: &mut Machine,
    mut enrolled: Enrollment,
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    verify: &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
    options: ChannelOptions<'_>,
) -> io::Result<()> {
    let ChannelOptions {
        verified_workspace,
        source,
    } = options;
    // Setup may narrow the attested roles to worker for the new project.
    // Renew against the binding actually admitted on this channel.
    let binding = enrolled.binding.clone();
    let mut refresh_at = refresh_deadline(&enrolled);
    let mut mcp = Mcp::new(enrolled.session.clone());
    let mut renewal = Renewal {
        machine,
        enrolled: &mut enrolled,
        binding: &binding,
        verify,
        at: &mut refresh_at,
    };

    let staging = source.as_ref().filter(|_| verified_workspace.is_some());
    serve_requests(io, &mut mcp, &mut renewal, staging).await
}

async fn serve_requests(
    io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
    mcp: &mut Mcp,
    renewal: &mut Renewal<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    source: Option<&Arc<dyn SourceCapture>>,
) -> io::Result<()> {
    while let Some(frame) = io.read(mcp, renewal).await? {
        let request = decode_frame(&frame)?;
        if request == cancel_request(&request["cancel_request_id"]) {
            // A cancellation can cross a reply that was already sent.
            continue;
        }
        if let Some(source) = source {
            source.verify_native_request(request["method"].as_str().unwrap_or_default(), &frame)?;
        }
        let id = request["id"].clone();
        let replay = requested_write_id(&request);
        let Some(deadline) = broker_deadline(&request) else {
            io.reply(&request_timeout(id, replay)).await?;
            continue;
        };
        match renewal
            .before_source(io, mcp, source, &request, deadline)
            .await?
        {
            Some(Disposition::Continue) => continue,
            Some(_) => return Ok(()),
            None => {}
        }
        let window = RequestWindow {
            id,
            replay,
            deadline,
        };
        let Some((response, disposition)) = io
            .exchange(
                mcp,
                renewal.binding,
                (source, &mut *renewal.verify),
                request,
                window,
            )
            .await?
        else {
            return Ok(());
        };
        io.reply(&response).await?;
        if disposition != Disposition::Continue {
            return Ok(());
        }
    }
    Ok(())
}

fn update_session(mcp: &mut Mcp, enrolled: &Enrollment) {
    mcp.session = enrolled.session.clone();
    mcp.catalog.clear();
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
        let mut check = LiveBinding::new(None, self.verify);
        renew(self.machine, self.enrolled, self.binding, &mut check).await?;
        update_session(mcp, self.enrolled);
        *self.at = refresh_deadline(self.enrolled);
        Ok(())
    }
}

pub struct BrokerIo<'a, R, W> {
    reader: &'a mut R,
    writer: &'a mut W,
    buffer: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> BrokerIo<'_, R, W> {
    async fn read(
        &mut self,
        mcp: &mut Mcp,
        renewal: &mut Renewal<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
    ) -> io::Result<Option<Vec<u8>>> {
        let (error, frame) = loop {
            tokio::select! {
                biased;
                _ = sleep_until(*renewal.at) => {}
                _frame = read_frame_into(self.reader, FRAME_BYTES, &mut self.buffer) => return _frame,
            }
            match refresh_while_reading(self.reader, &mut self.buffer, renewal.refresh(mcp)).await?
            {
                RefreshRead::Refreshed => (),
                RefreshRead::Frame(frame) => return Ok(frame),
                RefreshRead::Cancelled(id) => self.reply(&cancelled(id)).await?,
                RefreshRead::Refused(error, frame) => break (error, frame),
            }
        };
        eprintln!("Checklist conversation credential refresh failed: {error}");
        if let Some(frame) = frame {
            let request = decode_frame(&frame)?;
            let response = refresh_failure(&request);
            timeout(FRAME_WRITE_BUDGET, write_frame(self.writer, &response)).await??;
        }
        Ok(None)
    }

    pub async fn reply(&mut self, response: &Value) -> io::Result<()> {
        timeout(FRAME_WRITE_BUDGET, write_frame(self.writer, response)).await?
    }

    async fn exchange(
        &mut self,
        mcp: &mut Mcp,
        binding: &BrokerBinding,
        (source, verify): (
            Option<&Arc<dyn SourceCapture>>,
            &mut impl AsyncFnMut(bool) -> io::Result<Option<Value>>,
        ),
        request: Value,
        window: RequestWindow,
    ) -> io::Result<Option<BrokerReply>> {
        if let Some(reply) = proof::reject_after_enrollment(&request) {
            return Ok(Some((reply, Disposition::Continue)));
        }
        let (announce, notice) = oneshot::channel();
        let (acknowledge, acknowledged) = oneshot::channel();
        let dispatch = async move |command| {
            announce.send(command).map_err(|_| Error::Network)?;
            acknowledged.await.map_err(|_| Error::Network)
        };
        let deadline = window.deadline;
        let exchange = async {
            let mut check = LiveBinding::new(source, verify);
            let response =
                broker_exchange(mcp, binding, &mut check, request, deadline, dispatch).await;
            (response, Disposition::from_revocation(check.lost))
        };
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
                _control = read_frame_into(self.reader, FRAME_BYTES, &mut self.buffer) => {
                    let Some(frame) = _control? else { return Ok(None); };
                    if let Some(reply) = dispatch.control(decode_frame(&frame)?)? {
                        return Ok(Some(reply));
                    }
                }
                _response = &mut exchange => return Ok(Some(_response)),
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

pub type BrokerReply = (Value, Disposition);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Disposition {
    Continue,
    Revoked,
    Closing,
}

impl Disposition {
    fn from_revocation(revoked: bool) -> Self {
        if revoked {
            Self::Revoked
        } else {
            Self::Continue
        }
    }
}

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
        let disposition = if self.announced.is_some() && !confirmed {
            Disposition::Closing
        } else {
            Disposition::Continue
        };
        (response, disposition)
    }

    fn control(&mut self, control: Value) -> io::Result<Option<BrokerReply>> {
        let id = &self.window.id;
        if self.acknowledge.is_none() {
            return Err(io::Error::other(
                "unexpected control after Checklist dispatch",
            ));
        }
        if control == cancel_request(id) {
            return Ok(Some((cancelled(id.clone()), Disposition::Continue)));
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
                Disposition::Closing,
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
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> io::Result<()> {
    let refresh = machine.refresh_session(enrolled, binding, check);
    match timeout(REFRESH_BUDGET, refresh).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) if !error.uncertain() => Err(io::Error::other(error)),
        // A refresh response may have been lost after rotation. Use a fresh
        // attestation and enrollment. Never present the spent refresh again.
        _ => timeout(REFRESH_BUDGET, reenroll(machine, enrolled, binding, check)).await?,
    }
}

async fn reenroll(
    machine: &mut Machine,
    enrolled: &mut Enrollment,
    binding: &BrokerBinding,
    check: &mut LiveBinding<'_, impl AsyncFnMut(bool) -> io::Result<Option<Value>>>,
) -> io::Result<()> {
    let credentials = check
        .confirm(true)
        .await
        .map_err(io::Error::other)?
        .ok_or_else(|| io::Error::other("supervisor did not supply current machine credentials"))?;
    machine
        .recover_session(enrolled, binding, credentials, check)
        .await
        .map_err(io::Error::other)
}

fn cancelled(id: Value) -> Value {
    rpc_error(id, -32800, "Checklist request cancelled.")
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
