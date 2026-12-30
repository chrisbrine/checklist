//! Restricted Claude Desktop peer transport and correlated observations.

mod outcome;
pub mod peer;

#[cfg(target_os = "macos")]
pub mod macos;

use checklist_cli_native_proof::desktop::{
    Dispatch, DispatchError, Provider, Target, admit, before_deadline, claim, release,
};
use checklist_client::commands::Machine;
use outcome::{OutcomeSink, publish_frame, record_uncertainty};
use peer::{Frame, Peer};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const STATUS_WINDOW: Duration = Duration::from_secs(300);

#[cfg(target_os = "macos")]
tokio::task_local! {
    // Scoped to one dispatch write. Launch-proof traffic uses its own timeout.
    static DELIVERY_DEADLINE: Instant;
}

#[derive(Clone, Eq, PartialEq)]
pub struct Endpoint {
    pub conversation: Uuid,
    pub peer: Peer,
    pub path: PathBuf,
    pub device: u64,
    pub inode: u64,
}

impl Endpoint {
    fn permits(&self, target: &Target) -> bool {
        self.conversation == target.conversation
            && self.peer.pid > 1
            && self.peer.started_at != 0
            && self.inode != 0
            && self.path.is_absolute()
            && self
                .path
                .file_name()
                .is_some_and(|name| name == format!("{}.sock", self.peer.pid).as_str())
    }
}

pub trait ClaudeHost: Sync {
    /// The independently verified exact conversation, signed process and
    /// registry/socket identity. Unassigned and ambiguous processes return None.
    fn endpoint(&self, target: &Target) -> Option<Endpoint>;
    /// A private, broker-owned listener. It is outside the agent write boundary.
    fn reply_address(&self) -> &str;
    fn write(&self, endpoint: &Endpoint, frame: &[u8]) -> impl Future<Output = PeerWrite> + Send;
}

#[derive(Clone, Copy)]
pub enum PeerWrite {
    Written,
    RefusedBeforeWrite,
    #[cfg(target_os = "macos")]
    Uncertain,
}

impl PeerWrite {
    fn result(self) -> (Dispatch, &'static str) {
        match self {
            Self::Written => (Dispatch::TransportWritten, "transport_written"),
            Self::RefusedBeforeWrite => (Dispatch::Pickup, "refused"),
            #[cfg(target_os = "macos")]
            Self::Uncertain => (Dispatch::Uncertain, "uncertain"),
        }
    }
}

/// The broker shares this collection between dispatch and the listener for
/// the current enrollment. HTTPS reconciliation uses the original receipt.
#[derive(Default)]
pub struct Receipts(Mutex<Vec<Arc<Receipt>>>);

struct Receipt {
    target: Target,
    endpoint: Endpoint,
    delivery: Uuid,
    lease: Uuid,
    intent: Uuid,
    message: Uuid,
    reply_allowed: bool,
    started: Instant,
    progress: Mutex<Progress>,
    publish: tokio::sync::Mutex<()>,
}

#[derive(Clone, Copy)]
enum Phase {
    Writing,
    Result(PeerWrite),
    Durable,
    Closed,
}

struct Progress {
    phase: Phase,
    pending_status: Option<&'static str>,
    pending_reply: Option<String>,
    reply_used: bool,
}

fn receipt_is_current(receipt: &Receipt) -> bool {
    let p = receipt.progress.lock().expect("Claude receipt state");
    match p.phase {
        Phase::Writing | Phase::Result(_) => true,
        Phase::Durable => receipt.started.elapsed() < STATUS_WINDOW || (receipt.reply_allowed && !p.reply_used),
        Phase::Closed => false,
    }
}

fn receipt_is_unresolved(receipt: &Receipt, target: &Target) -> bool {
    if receipt.target != *target { return false; }
    let p = receipt.progress.lock().expect("Claude receipt state");
    match p.phase {
        Phase::Writing | Phase::Result(_) => true,
        Phase::Durable => p.pending_reply.is_some() || (p.pending_status.is_some() && receipt.started.elapsed() < STATUS_WINDOW),
        Phase::Closed => false,
    }
}

impl Receipts {
    fn current(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Receipt>>> {
        let mut receipts = self.0.lock().expect("Claude receipt collection");
        receipts.retain(|receipt| receipt_is_current(receipt));
        receipts
    }

    fn unresolved(&self, target: &Target) -> Option<Arc<Receipt>> {
        self.current()
            .iter()
            .find(|receipt| receipt_is_unresolved(receipt, target))
            .cloned()
    }
}

pub async fn dispatch(
    machine: &Machine,
    target: &Target,
    host: &impl ClaudeHost,
    receipts: &Receipts,
) -> Result<Dispatch, DispatchError> {
    dispatch_hint(machine, target, host, receipts, None).await
}

pub async fn dispatch_hint(
    machine: &Machine,
    target: &Target,
    host: &impl ClaudeHost,
    receipts: &Receipts,
    message: Option<Uuid>,
) -> Result<Dispatch, DispatchError> {
    if target.provider != Provider::Claude {
        return Ok(Dispatch::Pickup);
    }
    if let Some(receipt) = receipts.unresolved(target) {
        return reconcile(machine, &receipt).await;
    }
    let Some(note) = claim(machine, target, message).await? else {
        return Ok(Dispatch::NoJob);
    };
    let deadline = note.deadline(time::OffsetDateTime::now_utc());
    let endpoint = host
        .endpoint(target)
        .filter(|endpoint| endpoint.permits(target));
    let (Some(mut content), Some(deadline), Some(endpoint)) = (note.content(), deadline, endpoint)
    else {
        release(machine, target, &note).await?;
        return Ok(Dispatch::Pickup);
    };
    let admission = admit(machine, target, &note).await?;
    let reply_allowed = note.reply_allowed && admission.reply_allowed;
    if reply_allowed {
        content.push_str(&format!(
            "\n\nTo reply once, send CHECKLIST_REPLY {}: followed by your reply to {}.",
            note.message_id,
            host.reply_address()
        ));
    }
    let frame = peer::envelope(&content, note.message_id, host.reply_address());
    let receipt = Receipt {
        target: target.clone(),
        endpoint,
        delivery: note.delivery_id,
        lease: note.lease,
        intent: admission.intent,
        message: note.message_id,
        reply_allowed,
        started: Instant::now(),
        progress: Mutex::new(Progress {
            phase: Phase::Writing,
            pending_status: None,
            pending_reply: None,
            reply_used: false,
        }),
        publish: tokio::sync::Mutex::new(()),
    };
    send_admitted(machine, host, receipts, receipt, frame.as_deref(), deadline).await
}

async fn send_admitted(
    service: &impl OutcomeSink,
    host: &impl ClaudeHost,
    receipts: &Receipts,
    receipt: Receipt,
    frame: Option<&[u8]>,
    deadline: Instant,
) -> Result<Dispatch, DispatchError> {
    let receipt = Arc::new(receipt);
    receipts.current().push(receipt.clone());
    let written = if let Some(frame) = frame
        && host.endpoint(&receipt.target).as_ref() == Some(&receipt.endpoint)
        && before_deadline(deadline)
    {
        let write = async { host.write(&receipt.endpoint, frame).await };
        #[cfg(target_os = "macos")]
        let write = DELIVERY_DEADLINE.scope(deadline, write);
        write.await
    } else {
        PeerWrite::RefusedBeforeWrite
    };
    receipt.progress.lock().expect("Claude receipt state").phase = Phase::Result(written);
    reconcile(service, &receipt).await
}

async fn reconcile_phase(
    service: &impl OutcomeSink, receipt: &Receipt,
) -> Result<Option<Dispatch>, DispatchError> {
    let phase = receipt.progress.lock().expect("Claude receipt state").phase;
    match phase {
        Phase::Writing => Ok(Some(Dispatch::Uncertain)),
        Phase::Closed => Ok(Some(Dispatch::Pickup)),
        Phase::Durable => Ok(None),
        Phase::Result(written) => {
            let (outcome, kind) = written.result();
            if !service.result(receipt, &json!({"kind":kind})).await? {
                return Err(DispatchError::InvalidReceipt);
            }
            let mut progress = receipt.progress.lock().expect("Claude receipt state");
            if outcome != Dispatch::TransportWritten {
                progress.phase = Phase::Closed;
                return Ok(Some(outcome));
            }
            progress.phase = Phase::Durable;
            Ok(None)
        }
    }
}

async fn reconcile(service: &impl OutcomeSink, receipt: &Receipt) -> Result<Dispatch, DispatchError> {
    let _publish = receipt.publish.lock().await;
    if let Some(done) = reconcile_phase(service, receipt).await? { return Ok(done); }
    let (status, reply) = {
        let p = receipt.progress.lock().expect("Claude receipt state");
        (p.pending_status, p.pending_reply.clone())
    };
    let mut outcome = Dispatch::TransportWritten;
    for frame in [status.map(Frame::Status), reply.map(Frame::Reply)].into_iter().flatten() {
        let pub_res = if matches!(frame, Frame::Status(_)) && receipt.started.elapsed() >= STATUS_WINDOW {
            Ok(false)
        } else {
            publish_frame(service, receipt, &frame).await
        };
        if pub_res.is_err() { outcome = Dispatch::Uncertain; }
        if pub_res.is_err() && !record_uncertainty(service, receipt, &frame).await { continue; }
        let mut p = receipt.progress.lock().expect("Claude receipt state");
        match frame {
            Frame::Status(_) => p.pending_status = None,
            Frame::Reply(_) => p.pending_reply = None,
        }
    }
    Ok(outcome)
}

#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
pub async fn receive(
    machine: &Machine,
    host: &impl ClaudeHost,
    receipts: &Receipts,
    stream: tokio::net::UnixStream,
    verified_peer: impl Fn(&tokio::net::UnixStream) -> Option<Peer>,
) -> Result<bool, DispatchError> {
    use tokio::io::BufReader;

    let Some(peer) = verified_peer(&stream) else {
        return Ok(false);
    };
    let mut input = BufReader::new(stream);
    let frame = checklist_client::commands::mcp::channel::read_frame(&mut input, 256 * 1024 - 1);
    let Ok(Ok(Some(mut frame))) = tokio::time::timeout(Duration::from_secs(5), frame).await else {
        return Ok(false);
    };
    if verified_peer(input.get_ref()) != Some(peer) {
        return Ok(false);
    }
    frame.push(b'\n');
    receive_frame(machine, host, receipts, peer, &frame).await
}

async fn receive_frame(
    service: &impl OutcomeSink,
    host: &impl ClaudeHost,
    receipts: &Receipts,
    actual: Peer,
    bytes: &[u8],
) -> Result<bool, DispatchError> {
    let Some((receipt, frame)) = find_matching_frame(receipts, actual, bytes) else {
        return Ok(false);
    };
    if host.endpoint(&receipt.target).as_ref() != Some(&receipt.endpoint) {
        return Ok(false);
    }
    let Some(frame) = accept_if_durable(&receipt, frame) else {
        return Ok(true);
    };
    let Some(frame) = frame else {
        return Ok(false);
    };
    let _publish = receipt.publish.lock().await;
    {
        let progress = receipt.progress.lock().expect("Claude receipt state");
        // A later callback cannot replace a staged observation whose outcome is unknown.
        if match &frame {
            Frame::Status(_) => progress.pending_status.is_some(),
            Frame::Reply(_) => progress.pending_reply.is_some(),
        } {
            return Ok(false);
        }
    }
    publish_frame(service, &receipt, &frame).await
}

fn find_matching_frame(receipts: &Receipts, actual: Peer, bytes: &[u8]) -> Option<(Arc<Receipt>, Frame)> {
    let candidates = receipts.current();
    let mut matches = candidates.iter().filter_map(|r| decode_live_frame(r, actual, bytes));
    let matching = matches.next()?;
    matches.next().is_none().then_some(matching)
}

fn decode_live_frame(r: &Arc<Receipt>, actual: Peer, bytes: &[u8]) -> Option<(Arc<Receipt>, Frame)> {
    let frame = peer::decode(bytes, r.endpoint.peer, actual, r.message, r.reply_allowed)?;
    if matches!(frame, Frame::Status(_)) && r.started.elapsed() >= STATUS_WINDOW { return None; }
    Some((r.clone(), frame))
}

fn accept_if_durable(receipt: &Receipt, frame: Frame) -> Option<Option<Frame>> {
    let mut p = receipt.progress.lock().expect("Claude receipt state");
    match p.phase {
        Phase::Writing | Phase::Result(_) => { stage_pending_frame(&mut p, frame); None }
        Phase::Closed => Some(None),
        Phase::Durable => Some(Some(frame)),
    }
}

fn stage_pending_frame(p: &mut Progress, frame: Frame) {
    match frame {
        Frame::Status(status) => p.pending_status = Some(status),
        Frame::Reply(body) => { p.pending_reply.get_or_insert(body); }
    }
}

#[cfg(test)]
mod tests;
