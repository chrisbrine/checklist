//! Restricted Claude Desktop peer transport and correlated observations.

pub mod peer;

#[cfg(target_os = "macos")]
pub mod macos;

use super::{Dispatch, DispatchError, Provider, Target, admit, claim, release};
use checklist_client::commands::{Error as ClientError, Machine};
use peer::{Frame, Peer};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use uuid::Uuid;

const STATUS_WINDOW: Duration = Duration::from_secs(300);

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

pub trait ClaudeHost {
    /// The independently verified exact conversation, signed process and
    /// registry/socket identity. Unassigned and ambiguous processes return None.
    fn endpoint(&self, target: &Target) -> Option<Endpoint>;
    /// A private, broker-owned listener. It is outside the agent write boundary.
    fn reply_address(&self) -> &str;
    fn write(&self, endpoint: &Endpoint, frame: &[u8]) -> impl Future<Output = PeerWrite>;
}

#[derive(Clone, Copy)]
pub enum PeerWrite {
    Written,
    RefusedBeforeWrite,
    Uncertain,
}

impl PeerWrite {
    fn result(self) -> (Dispatch, &'static str) {
        match self {
            Self::Written => (Dispatch::TransportWritten, "transport_written"),
            Self::RefusedBeforeWrite => (Dispatch::Pickup, "refused"),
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

impl Receipts {
    fn current(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Receipt>>> {
        let mut receipts = self.0.lock().expect("Claude receipt collection");
        receipts.retain(|receipt| {
            let progress = receipt.progress.lock().expect("Claude receipt state");
            match progress.phase {
                Phase::Writing | Phase::Result(_) => true,
                Phase::Durable => {
                    receipt.started.elapsed() < STATUS_WINDOW
                        || (receipt.reply_allowed && !progress.reply_used)
                }
                Phase::Closed => false,
            }
        });
        receipts
    }

    fn unresolved(&self, target: &Target) -> Option<Arc<Receipt>> {
        self.current()
            .iter()
            .find(|receipt| {
                if receipt.target != *target {
                    return false;
                }
                let progress = receipt.progress.lock().expect("Claude receipt state");
                match progress.phase {
                    Phase::Writing | Phase::Result(_) => true,
                    Phase::Durable => {
                        progress.pending_reply.is_some()
                            || (progress.pending_status.is_some()
                                && receipt.started.elapsed() < STATUS_WINDOW)
                    }
                    Phase::Closed => false,
                }
            })
            .cloned()
    }
}

pub async fn dispatch(
    machine: &Machine,
    target: &Target,
    host: &impl ClaudeHost,
    receipts: &Receipts,
) -> Result<Dispatch, DispatchError> {
    if target.provider != Provider::Claude {
        return Ok(Dispatch::Pickup);
    }
    if let Some(receipt) = receipts.unresolved(target) {
        return reconcile(machine, &receipt).await;
    }
    let Some(note) = claim(machine, target).await? else {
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
        && super::before_deadline(deadline)
    {
        host.write(&receipt.endpoint, frame).await
    } else {
        PeerWrite::RefusedBeforeWrite
    };
    receipt.progress.lock().expect("Claude receipt state").phase = Phase::Result(written);
    reconcile(service, &receipt).await
}

async fn reconcile(
    service: &impl OutcomeSink,
    receipt: &Receipt,
) -> Result<Dispatch, DispatchError> {
    let _publish = receipt.publish.lock().await;
    let phase = receipt.progress.lock().expect("Claude receipt state").phase;
    match phase {
        Phase::Writing => return Ok(Dispatch::Uncertain),
        Phase::Closed => return Ok(Dispatch::Pickup),
        Phase::Durable => {}
        Phase::Result(written) => {
            let (outcome, kind) = written.result();
            if !service.result(receipt, &json!({"kind":kind})).await? {
                return Err(DispatchError::InvalidReceipt);
            }
            let mut progress = receipt.progress.lock().expect("Claude receipt state");
            if outcome != Dispatch::TransportWritten {
                progress.phase = Phase::Closed;
                return Ok(outcome);
            }
            progress.phase = Phase::Durable;
        }
    }
    let (status, reply) = {
        let progress = receipt.progress.lock().expect("Claude receipt state");
        (progress.pending_status, progress.pending_reply.clone())
    };
    let mut outcome = Dispatch::TransportWritten;
    for frame in [status.map(Frame::Status), reply.map(Frame::Reply)]
        .into_iter()
        .flatten()
    {
        let publication =
            if matches!(frame, Frame::Status(_)) && receipt.started.elapsed() >= STATUS_WINDOW {
                Ok(false)
            } else {
                publish_frame(service, receipt, &frame).await
            };
        if publication.is_err() {
            outcome = Dispatch::Uncertain;
            if !record_uncertainty(service, receipt, &frame).await {
                continue;
            }
        }
        let mut progress = receipt.progress.lock().expect("Claude receipt state");
        match frame {
            Frame::Status(_) => progress.pending_status = None,
            Frame::Reply(_) => progress.pending_reply = None,
        }
    }
    Ok(outcome)
}

pub async fn record_frame(
    machine: &Machine,
    host: &impl ClaudeHost,
    receipts: &Receipts,
    actual: Peer,
    bytes: &[u8],
) -> Result<bool, DispatchError> {
    receive_frame(machine, host, receipts, actual, bytes).await
}

#[cfg(any(target_os = "macos", all(target_os = "linux", debug_assertions)))]
pub(crate) async fn receive(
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
    record_frame(machine, host, receipts, peer, &frame).await
}

async fn receive_frame(
    service: &impl OutcomeSink,
    host: &impl ClaudeHost,
    receipts: &Receipts,
    actual: Peer,
    bytes: &[u8],
) -> Result<bool, DispatchError> {
    let (receipt, frame) = {
        let candidates = receipts.current();
        let mut matches = candidates.iter().filter_map(|receipt| {
            let frame = peer::decode(
                bytes,
                receipt.endpoint.peer,
                actual,
                receipt.message,
                receipt.reply_allowed,
            )?;
            if matches!(frame, Frame::Status(_)) && receipt.started.elapsed() >= STATUS_WINDOW {
                return None;
            }
            Some((receipt.clone(), frame))
        });
        let Some(matching) = matches.next() else {
            return Ok(false);
        };
        if matches.next().is_some() {
            return Ok(false);
        }
        matching
    };
    if host.endpoint(&receipt.target).as_ref() != Some(&receipt.endpoint) {
        return Ok(false);
    }
    {
        let mut progress = receipt.progress.lock().expect("Claude receipt state");
        match progress.phase {
            Phase::Writing | Phase::Result(_) => {
                match frame {
                    Frame::Status(status) => progress.pending_status = Some(status),
                    Frame::Reply(body) => {
                        progress.pending_reply.get_or_insert(body);
                    }
                }
                return Ok(true);
            }
            Phase::Closed => return Ok(false),
            Phase::Durable => {}
        }
    }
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

async fn publish_frame(
    service: &impl OutcomeSink,
    receipt: &Receipt,
    frame: &Frame,
) -> Result<bool, DispatchError> {
    let mut observation = json!({"delivery_id":receipt.delivery,"intent":receipt.intent,
        "original_message_id":receipt.message});
    let reply = match frame {
        Frame::Reply(body) => {
            if receipt
                .progress
                .lock()
                .expect("Claude receipt state")
                .reply_used
            {
                return Ok(false);
            }
            observation["kind"] = json!("claude_reply");
            observation["body"] = json!(body);
            true
        }
        Frame::Status(status) => {
            observation["kind"] = json!("claude_status");
            observation["status"] = json!(status);
            false
        }
    };
    // The wire route keys observations to the admitted intent and original message.
    // Replay the exact payload, including those keys, across ambiguous responses.
    let result = retry(async || service.observation(&receipt.target, &observation).await).await;
    if result.is_err() {
        let kind = if reply { "reply" } else { "status" };
        eprintln!(
            "Claude {kind} observation for delivery {} is uncertain after 3 attempts.",
            receipt.delivery
        );
    }
    let recorded = result?;
    if reply && recorded {
        receipt
            .progress
            .lock()
            .expect("Claude receipt state")
            .reply_used = true;
    }
    Ok(recorded)
}

async fn record_uncertainty(service: &impl OutcomeSink, receipt: &Receipt, frame: &Frame) -> bool {
    let mut evidence = match frame {
        Frame::Status(status) => json!({
            "stage":"host_status_record_failed","failed_write":"delivery_host_status",
            "host_status":status,
        }),
        Frame::Reply(_) => json!({
            "stage":"native_reply_record_failed","failed_write":"native_reply_record",
        }),
    };
    evidence["attempts"] = json!(3);
    evidence["route_generation"] = json!(receipt.target.recipient_generation.to_string());
    let result = json!({"kind":"uncertain","receipt":evidence});
    if matches!(
        retry(async || service.result(receipt, &result).await).await,
        Ok(true)
    ) {
        return true;
    }
    eprintln!(
        "Claude observation uncertainty for delivery {} could not be saved; the callback remains staged.",
        receipt.delivery
    );
    false
}

async fn retry(
    mut record: impl AsyncFnMut() -> Result<bool, DispatchError>,
) -> Result<bool, DispatchError> {
    let mut result = record().await;
    for delay_ms in [50, 200] {
        if result.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        result = record().await;
    }
    result
}

trait OutcomeSink {
    fn result(
        &self,
        receipt: &Receipt,
        result: &Value,
    ) -> impl Future<Output = Result<bool, DispatchError>>;
    fn observation(
        &self,
        target: &Target,
        observation: &Value,
    ) -> impl Future<Output = Result<bool, DispatchError>>;
}

impl OutcomeSink for Machine {
    async fn result(&self, receipt: &Receipt, result: &Value) -> Result<bool, DispatchError> {
        let response = self
            .delivery_result(
                &receipt.delivery.to_string(),
                json!({"target":receipt.target.wire(),"effect":{
                    "lease":receipt.lease,"intent":receipt.intent,"result":result,
                }}),
            )
            .await;
        record_response(response, |data| data["recorded"] == true)
    }

    async fn observation(
        &self,
        target: &Target,
        observation: &Value,
    ) -> Result<bool, DispatchError> {
        let response = self
            .observations(json!({"target":target.wire(),"observation":observation}))
            .await;
        record_response(response, Value::is_object)
    }
}

fn record_response(
    response: Result<Value, ClientError>,
    recorded: impl FnOnce(&Value) -> bool,
) -> Result<bool, DispatchError> {
    let response = match response {
        Ok(response) => response,
        Err(ClientError::Invalid(_)) => return Ok(false),
        Err(ClientError::Http(status))
            if status.is_client_error() && !matches!(status.as_u16(), 408 | 425 | 429) =>
        {
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    match response["error"]["code"].as_str() {
        None if response.get("data").is_some_and(recorded) => Ok(true),
        Some(
            "FORBIDDEN"
            | "INVALID_INPUT"
            | "LEASE_LOST"
            | "NOT_FOUND"
            | "CONFLICT"
            | "EFFECT_REQUIRES_RECONCILIATION",
        ) => Ok(false),
        _ => Err(DispatchError::InvalidReceipt),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[derive(Default)]
    struct Service {
        lose_first_result: bool,
        observation_failures: usize,
        fallback_failures: usize,
        results: RefCell<Vec<(Uuid, Uuid, Uuid, Value)>>,
        observation_attempts: RefCell<Vec<Value>>,
        observations: RefCell<Vec<Value>>,
    }

    impl OutcomeSink for Service {
        async fn result(&self, receipt: &Receipt, result: &Value) -> Result<bool, DispatchError> {
            let mut results = self.results.borrow_mut();
            results.push((
                receipt.delivery,
                receipt.lease,
                receipt.intent,
                result.clone(),
            ));
            if self.lose_first_result && results.len() == 1 {
                return Err(checklist_client::commands::Error::Network.into());
            }
            if result["kind"] == "uncertain" {
                assert_eq!(self.observation_attempts.borrow().len(), 3);
                if results.len() <= self.fallback_failures + 1 {
                    return Err(checklist_client::commands::Error::Network.into());
                }
            }
            Ok(true)
        }

        async fn observation(
            &self,
            _: &Target,
            observation: &Value,
        ) -> Result<bool, DispatchError> {
            assert!(
                !self.results.borrow().is_empty(),
                "observation preceded the result"
            );
            let mut attempts = self.observation_attempts.borrow_mut();
            attempts.push(observation.clone());
            if attempts.len() <= self.observation_failures {
                return Err(checklist_client::commands::Error::Network.into());
            }
            self.observations.borrow_mut().push(observation.clone());
            Ok(true)
        }
    }

    struct Host<'a> {
        service: &'a Service,
        receipts: &'a Receipts,
        endpoint: &'a Endpoint,
        message: Uuid,
        reply: bool,
        writes: Cell<usize>,
    }

    impl ClaudeHost for Host<'_> {
        fn endpoint(&self, target: &Target) -> Option<Endpoint> {
            self.endpoint.permits(target).then(|| self.endpoint.clone())
        }

        fn reply_address(&self) -> &str {
            "uds:/fixtures/listener.sock"
        }

        async fn write(&self, endpoint: &Endpoint, _: &[u8]) -> PeerWrite {
            self.writes.set(self.writes.get() + 1);
            let frame = if self.reply {
                json!({"type":"user","message":{"content":
                    format!("CHECKLIST_REPLY {}: Synthetic reply", self.message)}})
            } else {
                json!({"type":"control","action":"peer_message_status",
                "orig_msg_id":self.message,"status":"held"})
            };
            let frame = format!("{frame}\n");
            let unbound_peer = Peer {
                started_at: endpoint.peer.started_at + 1,
                ..endpoint.peer
            };
            assert!(
                !receive_frame(
                    self.service,
                    self,
                    self.receipts,
                    unbound_peer,
                    frame.as_bytes()
                )
                .await
                .unwrap()
            );
            assert!(
                receive_frame(
                    self.service,
                    self,
                    self.receipts,
                    endpoint.peer,
                    frame.as_bytes()
                )
                .await
                .unwrap()
            );
            assert!(self.service.results.borrow().is_empty());
            assert!(self.service.observations.borrow().is_empty());
            PeerWrite::Written
        }
    }

    async fn early_callback(
        lose_first_result: bool,
        observation_failures: usize,
        fallback_failures: usize,
        reply: bool,
    ) {
        let target = Target {
            project_id: "fixture-project".into(),
            session_id: "fixture-session".into(),
            recipient_generation: 1,
            installation: "fixture-installation".into(),
            conversation: Uuid::new_v4(),
            provider: Provider::Claude,
        };
        let endpoint = Endpoint {
            conversation: target.conversation,
            peer: Peer {
                pid: 42,
                uid: 501,
                started_at: 1234,
            },
            path: "/fixtures/42.sock".into(),
            device: 4,
            inode: 5,
        };
        let message = Uuid::new_v4();
        let service = Service {
            lose_first_result,
            observation_failures,
            fallback_failures,
            ..Service::default()
        };
        let receipts = Receipts::default();
        let host = Host {
            service: &service,
            receipts: &receipts,
            endpoint: &endpoint,
            message,
            reply,
            writes: Cell::new(0),
        };
        let receipt = Receipt {
            target: target.clone(),
            endpoint: endpoint.clone(),
            delivery: Uuid::new_v4(),
            lease: Uuid::new_v4(),
            intent: Uuid::new_v4(),
            message,
            reply_allowed: reply,
            started: Instant::now(),
            progress: Mutex::new(Progress {
                phase: Phase::Writing,
                pending_status: None,
                pending_reply: None,
                reply_used: false,
            }),
            publish: tokio::sync::Mutex::new(()),
        };
        let expected = (
            receipt.delivery,
            receipt.lease,
            receipt.intent,
            json!({"kind":"transport_written"}),
        );
        let frame = peer::envelope("Synthetic note", message, host.reply_address()).unwrap();
        let dispatched = send_admitted(
            &service,
            &host,
            &receipts,
            receipt,
            Some(&frame),
            Instant::now() + Duration::from_secs(10),
        )
        .await;
        if lose_first_result {
            assert!(matches!(
                dispatched,
                Err(DispatchError::Client(
                    checklist_client::commands::Error::Network
                ))
            ));
            assert!(service.observations.borrow().is_empty());
            let pending = receipts
                .unresolved(&target)
                .expect("retain receipt after a lost result");
            assert_eq!(
                reconcile(&service, &pending).await.unwrap(),
                Dispatch::TransportWritten
            );
            assert_eq!(
                *service.results.borrow(),
                vec![expected.clone(), expected.clone()]
            );
        } else if observation_failures == 3 {
            assert_eq!(
                service.observation_attempts.borrow().len(),
                3,
                "bounded retries before the next dispatch"
            );
            assert_eq!(dispatched.unwrap(), Dispatch::Uncertain);
            assert!(service.observations.borrow().is_empty());
            let evidence = if reply {
                json!({"stage":"native_reply_record_failed","failed_write":"native_reply_record",
                    "route_generation":"1","attempts":3})
            } else {
                json!({"stage":"host_status_record_failed","failed_write":"delivery_host_status",
                    "route_generation":"1","attempts":3,"host_status":"held"})
            };
            let uncertain = (
                expected.0,
                expected.1,
                expected.2,
                json!({"kind":"uncertain","receipt":evidence}),
            );
            let mut results = vec![expected.clone()];
            results.extend(std::iter::repeat_n(
                uncertain,
                (fallback_failures + 1).min(3),
            ));
            assert_eq!(
                *service.results.borrow(),
                results,
                "persist observation uncertainty after the bounded retries"
            );
            if fallback_failures < 3 {
                assert!(receipts.unresolved(&target).is_none());
                assert_eq!(host.writes.get(), 1);
                return;
            }
            let pending = receipts
                .unresolved(&target)
                .expect("next dispatch finds the original receipt if both writes failed");
            assert_eq!(
                reconcile(&service, &pending).await.unwrap(),
                Dispatch::TransportWritten
            );
            assert_eq!(*service.results.borrow(), results);
        } else {
            assert_eq!(dispatched.unwrap(), Dispatch::TransportWritten);
            assert_eq!(*service.results.borrow(), vec![expected.clone()]);
        }
        assert!(receipts.unresolved(&target).is_none());
        assert_eq!(host.writes.get(), 1);
        let mut observation = json!({"delivery_id":expected.0,"intent":expected.2,
            "original_message_id":message});
        if reply {
            observation["kind"] = json!("claude_reply");
            observation["body"] = json!("Synthetic reply");
        } else {
            observation["kind"] = json!("claude_status");
            observation["status"] = json!("held");
        }
        assert_eq!(*service.observations.borrow(), vec![observation.clone()]);
        assert_eq!(
            *service.observation_attempts.borrow(),
            vec![observation; observation_failures + 1]
        );
    }

    #[tokio::test]
    async fn claude_broker_stages_a_peer_status_during_the_write() {
        early_callback(false, 0, 0, false).await;
    }

    #[tokio::test]
    async fn claude_broker_replays_the_exact_result_after_loss_without_writing_again() {
        early_callback(true, 0, 0, false).await;
    }

    #[tokio::test]
    async fn claude_broker_retries_a_staged_status_in_the_same_dispatch() {
        early_callback(false, 1, 0, false).await;
    }

    #[tokio::test]
    async fn claude_broker_marks_a_lost_status_uncertain() {
        early_callback(false, 3, 0, false).await;
    }

    #[tokio::test]
    async fn claude_broker_marks_a_lost_reply_uncertain() {
        early_callback(false, 3, 0, true).await;
    }

    #[tokio::test]
    async fn claude_broker_recovers_a_staged_status_after_observation_loss() {
        early_callback(false, 3, 3, false).await;
    }

    #[tokio::test]
    async fn claude_broker_recovers_a_staged_reply_after_observation_loss() {
        early_callback(false, 3, 3, true).await;
    }
}
