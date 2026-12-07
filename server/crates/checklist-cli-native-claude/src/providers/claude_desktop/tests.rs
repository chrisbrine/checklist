use super::*;
use checklist_client::commands::Error as ClientError;
use serde_json::Value;
use std::sync::{
    Mutex,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct Service {
    lose_first_result: bool,
    observation_failures: usize,
    fallback_failures: usize,
    results: Mutex<Vec<Record>>,
    observation_attempts: Mutex<Vec<Value>>,
    observations: Mutex<Vec<Value>>,
}

impl OutcomeSink for Service {
    async fn result(&self, receipt: &Receipt, result: &Value) -> Result<bool, DispatchError> {
        let mut results = self.results.lock().unwrap();
        results.push((
            receipt.delivery,
            receipt.lease,
            receipt.intent,
            result.clone(),
        ));
        if self.lose_first_result && results.len() == 1 {
            return Err(ClientError::Network.into());
        }
        let uncertain = result["kind"] == "uncertain";
        if uncertain {
            assert_eq!(self.observation_attempts.lock().unwrap().len(), 3);
        }
        if uncertain && results.len() <= self.fallback_failures + 1 {
            return Err(ClientError::Network.into());
        }
        Ok(true)
    }

    async fn observation(&self, _: &Target, observation: &Value) -> Result<bool, DispatchError> {
        assert!(
            !self.results.lock().unwrap().is_empty(),
            "observation preceded the result"
        );
        let mut attempts = self.observation_attempts.lock().unwrap();
        attempts.push(observation.clone());
        if attempts.len() <= self.observation_failures {
            return Err(ClientError::Network.into());
        }
        self.observations.lock().unwrap().push(observation.clone());
        Ok(true)
    }
}

struct Host<'a> {
    service: &'a Service,
    receipts: &'a Receipts,
    endpoint: &'a Endpoint,
    message: Uuid,
    reply: bool,
    writes: AtomicUsize,
}

impl ClaudeHost for Host<'_> {
    fn endpoint(&self, target: &Target) -> Option<Endpoint> {
        self.endpoint.permits(target).then(|| self.endpoint.clone())
    }

    fn reply_address(&self) -> &str {
        "uds:/fixtures/listener.sock"
    }

    async fn write(&self, endpoint: &Endpoint, _: &[u8]) -> PeerWrite {
        self.writes.fetch_add(1, Ordering::Relaxed);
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
        assert!(self.service.results.lock().unwrap().is_empty());
        assert!(self.service.observations.lock().unwrap().is_empty());
        PeerWrite::Written
    }
}

fn target() -> Target {
    Target {
        project_id: "fixture-project".into(),
        session_id: "fixture-session".into(),
        recipient_generation: 1,
        installation: "fixture-installation".into(),
        conversation: Uuid::new_v4(),
        provider: Provider::Claude,
    }
}

fn endpoint(conversation: Uuid) -> Endpoint {
    Endpoint {
        conversation,
        peer: Peer {
            pid: 42,
            uid: 501,
            started_at: 1234,
        },
        path: "/fixtures/42.sock".into(),
        device: 4,
        inode: 5,
    }
}

fn receipt(target: Target, endpoint: Endpoint, message: Uuid, reply_allowed: bool) -> Receipt {
    Receipt {
        target,
        endpoint,
        delivery: Uuid::new_v4(),
        lease: Uuid::new_v4(),
        intent: Uuid::new_v4(),
        message,
        reply_allowed,
        started: Instant::now(),
        progress: Mutex::new(Progress {
            phase: Phase::Writing,
            pending_status: None,
            pending_reply: None,
            reply_used: false,
        }),
        publish: tokio::sync::Mutex::new(()),
    }
}

type Record = (Uuid, Uuid, Uuid, Value);

struct ResultState<'a> {
    service: &'a Service,
    receipts: &'a Receipts,
    target: &'a Target,
    expected: &'a Record,
}

impl ResultState<'_> {
    fn check_observation(&self, message: Uuid, reply: bool, observation_failures: usize) {
        let mut observation = json!({"delivery_id":self.expected.0,"intent":self.expected.2,
            "original_message_id":message});
        if reply {
            observation["kind"] = json!("claude_reply");
            observation["body"] = json!("Synthetic reply");
        } else {
            observation["kind"] = json!("claude_status");
            observation["status"] = json!("held");
        }
        assert_eq!(
            *self.service.observations.lock().unwrap(),
            vec![observation.clone()]
        );
        assert_eq!(
            *self.service.observation_attempts.lock().unwrap(),
            vec![observation; observation_failures + 1]
        );
    }

    async fn check_lost_result(&self, dispatched: Result<Dispatch, DispatchError>) {
        assert!(matches!(
            dispatched,
            Err(DispatchError::Client(ClientError::Network))
        ));
        assert!(self.service.observations.lock().unwrap().is_empty());
        let pending = self
            .receipts
            .unresolved(self.target)
            .expect("retain receipt after a lost result");
        assert_eq!(
            reconcile(self.service, &pending).await.unwrap(),
            Dispatch::TransportWritten
        );
        assert_eq!(
            *self.service.results.lock().unwrap(),
            vec![self.expected.clone(), self.expected.clone()]
        );
    }

    async fn check_observation_failure(
        &self,
        dispatched: Result<Dispatch, DispatchError>,
        reply: bool,
    ) -> bool {
        assert_eq!(
            self.service.observation_attempts.lock().unwrap().len(),
            3,
            "bounded retries before the next dispatch"
        );
        assert_eq!(dispatched.unwrap(), Dispatch::Uncertain);
        assert!(self.service.observations.lock().unwrap().is_empty());
        let evidence = if reply {
            json!({"stage":"native_reply_record_failed","failed_write":"native_reply_record",
                "route_generation":"1","attempts":3})
        } else {
            json!({"stage":"host_status_record_failed","failed_write":"delivery_host_status",
                "route_generation":"1","attempts":3,"host_status":"held"})
        };
        let expected = self.expected;
        let uncertain = (
            expected.0,
            expected.1,
            expected.2,
            json!({"kind":"uncertain","receipt":evidence}),
        );
        let mut results = vec![expected.clone()];
        let failures = self.service.fallback_failures;
        results.extend(std::iter::repeat_n(uncertain, (failures + 1).min(3)));
        assert_eq!(
            *self.service.results.lock().unwrap(),
            results,
            "persist observation uncertainty after the bounded retries"
        );
        if failures < 3 {
            assert!(self.receipts.unresolved(self.target).is_none());
            return false;
        }
        let pending = self
            .receipts
            .unresolved(self.target)
            .expect("next dispatch finds the original receipt if both writes failed");
        assert_eq!(
            reconcile(self.service, &pending).await.unwrap(),
            Dispatch::TransportWritten
        );
        assert_eq!(*self.service.results.lock().unwrap(), results);
        true
    }
}

async fn early_callback(
    lose_first_result: bool,
    observation_failures: usize,
    fallback_failures: usize,
    reply: bool,
) {
    let target = target();
    let endpoint = endpoint(target.conversation);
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
        writes: AtomicUsize::new(0),
    };
    let receipt = receipt(target.clone(), endpoint.clone(), message, reply);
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
    let state = ResultState {
        service: &service,
        receipts: &receipts,
        target: &target,
        expected: &expected,
    };
    if lose_first_result {
        state.check_lost_result(dispatched).await;
    } else if observation_failures == 3 {
        let reconciled = state.check_observation_failure(dispatched, reply).await;
        if !reconciled {
            assert_eq!(host.writes.load(Ordering::Relaxed), 1);
            return;
        }
    } else {
        assert_eq!(dispatched.unwrap(), Dispatch::TransportWritten);
        assert_eq!(*service.results.lock().unwrap(), vec![expected.clone()]);
    }
    assert!(receipts.unresolved(&target).is_none());
    assert_eq!(host.writes.load(Ordering::Relaxed), 1);
    state.check_observation(message, reply, observation_failures);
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
