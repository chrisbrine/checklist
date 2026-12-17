use super::renewal::MIN_RENEW_AGE;
use super::*;
use tokio::sync::watch;
use crate::{hint::Wake, registry::Provider};
use std::{cell::RefCell, collections::VecDeque};
use tokio::runtime::Builder;
use uuid::Uuid;

type Frames = VecDeque<Result<HintFrame, Error>>;

struct FakeConn {
    frames: Frames,
    hang_after_frames: bool,
    renew_after: Option<Duration>,
    rotated: Option<watch::Receiver<u64>>,
}

impl FakeConn {
    fn from_frames(frames: Frames) -> Self {
        Self {
            frames,
            hang_after_frames: false,
            renew_after: None,
            rotated: None,
        }
    }
}

/// A fake server: each connection takes the next list of frames.
#[derive(Default)]
struct Fake {
    connections: RefCell<VecDeque<Result<Option<FakeConn>, Error>>>,
    checkpoints: RefCell<Vec<Option<String>>>,
    inactive: RefCell<Vec<DeliveryHint>>,
    inactive_reply: RefCell<Option<Error>>,
    inactive_delay: RefCell<Option<Duration>>,
    results: RefCell<Vec<(Uuid, Value)>>,
    result_reply: RefCell<Option<Error>>,
}

struct FakeStream {
    frames: Frames,
    hang_after_frames: bool,
}

impl HintStream for FakeStream {
    async fn next(&mut self) -> Result<Option<HintFrame>, Error> {
        if let Some(next) = self.frames.pop_front() {
            return next.map(Some);
        }
        if self.hang_after_frames {
            std::future::pending::<()>().await;
        }
        Ok(None)
    }
}

impl Server for Fake {
    type Stream = FakeStream;

    async fn connect(&self, checkpoint: Option<&str>) -> Result<Option<Opened<FakeStream>>, Error> {
        self.checkpoints
            .borrow_mut()
            .push(checkpoint.map(str::to_owned));
        let next = self.connections.borrow_mut().pop_front();
        next.unwrap_or_else(|| Ok(Some(FakeConn::from_frames(Frames::new()))))
            .map(|conn| {
                conn.map(|c| Opened {
                    stream: FakeStream {
                        frames: c.frames,
                        hang_after_frames: c.hang_after_frames,
                    },
                    renew_after: c.renew_after,
                    rotated: c.rotated,
                })
            })
    }

    async fn inactive(&self, hint: &DeliveryHint) -> Result<(), Error> {
        let delay = *self.inactive_delay.borrow();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        self.inactive.borrow_mut().push(hint.clone());
        self.inactive_reply.borrow_mut().take().map_or(Ok(()), Err)
    }

    async fn result(&self, delivery: Uuid, body: Value) -> Result<(), Error> {
        self.results.borrow_mut().push((delivery, body));
        self.result_reply.borrow_mut().take().map_or(Ok(()), Err)
    }
}

fn hint(session: Uuid) -> DeliveryHint {
    DeliveryHint {
        recipient_session_id: session,
        message_id: Uuid::new_v4(),
        wake: None,
    }
}

fn frame(hint: Option<DeliveryHint>, checkpoint: char) -> Result<HintFrame, Error> {
    Ok(HintFrame {
        hint,
        checkpoint: checkpoint.to_string().repeat(59),
    })
}

fn wake_hint(session: Uuid) -> DeliveryHint {
    let mut hint = hint(session);
    hint.wake = Some(Wake {
        delivery_id: Uuid::new_v4(),
        recipient_generation: 1,
        created_at: "2026-12-08T00:00:00Z".into(),
        ticket_key: Some("CL-2".into()),
        context: None,
    });
    hint
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(future)
}

struct NoProbe;

impl ProcessProbe for NoProbe {
    fn thread_id(&self, _: &Serving) -> io::Result<Option<String>> {
        panic!("an IDs-only hint reached the process probe")
    }
}

fn serving() -> Serving {
    Serving {
        shim_pid: 42,
        provider_pid: 41,
        provider_start: 1,
        container_id: "a".repeat(64),
        t3_container: true,
        provider: Provider::Claude,
        generation: 1,
    }
}

#[test]
fn a_live_session_keeps_its_note_and_an_absent_one_tells_the_sender() {
    let registry = Registry::default();
    let (live, absent) = (Uuid::new_v4(), Uuid::new_v4());
    let _registration = registry.register(live, serving());
    let consumer = Consumer::new("t3code-claude", Fake::default(), registry, NoProbe);
    let routed = block_on(consumer.route(&hint(live))).unwrap();
    assert_eq!(routed, Routed::Live(serving(), Outcome::MissingMetadata));
    assert!(consumer.server.inactive.borrow().is_empty());
    let absent_hint = hint(absent);
    assert_eq!(
        block_on(consumer.route(&absent_hint)).unwrap(),
        Routed::Inactive
    );
    let sent = consumer.server.inactive.borrow();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].recipient_session_id, absent);
    assert_eq!(sent[0].message_id, absent_hint.message_id);
}

#[test]
fn a_session_whose_channel_ended_counts_as_inactive() {
    let registry = Registry::default();
    let session = Uuid::new_v4();
    drop(registry.register(session, serving()));
    let consumer = Consumer::new("t3code-codex", Fake::default(), registry, NoProbe);
    assert_eq!(
        block_on(consumer.route(&hint(session))).unwrap(),
        Routed::Inactive
    );
}

#[test]
fn a_refused_notice_is_not_an_error_but_other_failures_are() {
    let consumer = Consumer::new(
        "t3code-claude",
        Fake::default(),
        Registry::default(),
        NoProbe,
    );
    let forbidden = Error::Http(reqwest_status(403));
    *consumer.server.inactive_reply.borrow_mut() = Some(forbidden);
    assert_eq!(
        block_on(consumer.route(&hint(Uuid::new_v4()))).unwrap(),
        Routed::NotEligible
    );
    *consumer.server.inactive_reply.borrow_mut() = Some(Error::Network);
    assert_eq!(
        block_on(consumer.route(&hint(Uuid::new_v4()))),
        Err(Error::Network)
    );
}

#[test]
fn a_connection_routes_hints_and_resumes_after_its_last_checkpoint() {
    let registry = Registry::default();
    let live = Uuid::new_v4();
    let _registration = registry.register(live, serving());
    let fake = Fake::default();
    let first: Frames = [
        frame(None, 'a'),
        frame(Some(hint(live)), 'b'),
        frame(Some(hint(Uuid::new_v4())), 'c'),
    ]
    .into();
    fake.connections
        .borrow_mut()
        .push_back(Ok(Some(FakeConn::from_frames(first))));
    let mut consumer = Consumer::new("agent-claude-1-claude", fake, registry, NoProbe);
    assert_eq!(block_on(consumer.connection()), Ok(Connected::Ended));
    assert_eq!(consumer.server.inactive.borrow().len(), 1);
    assert!(consumer.server.results.borrow().is_empty());
    assert_eq!(block_on(consumer.connection()), Ok(Connected::Ended));
    let checkpoints = consumer.server.checkpoints.borrow();
    assert_eq!(checkpoints[0], None);
    assert_eq!(checkpoints[1].as_deref(), Some("c".repeat(59).as_str()));
}

#[test]
fn the_consumer_posts_a_refusal_and_keeps_the_checkpoint_if_recording_fails() {
    let registry = Registry::default();
    let session = Uuid::new_v4();
    let registration = Serving {
        provider: Provider::Codex,
        ..serving()
    };
    let _registration = registry.register(session, registration);
    let hint = wake_hint(session);
    let delivery = hint.wake.as_ref().unwrap().delivery_id;
    let fake = Fake::default();
    let frames = [frame(Some(hint), 'b')].into();
    fake.connections
        .borrow_mut()
        .push_back(Ok(Some(FakeConn::from_frames(frames))));
    *fake.result_reply.borrow_mut() = Some(Error::Network);
    let mut consumer = Consumer::new("t3code-codex", fake, registry, NoProbe);
    assert_eq!(block_on(consumer.connection()), Ok(Connected::Ended));
    assert_eq!(consumer.checkpoint, Some("b".repeat(59)));
    assert_eq!(
        consumer.server.results.borrow().as_slice(),
        &[(
            delivery,
            json!({
                "recipient_session_id":session,"recipient_generation":1,
                "container_result":{"kind":"refused","reason":"codex_unsupported"},
            })
        )]
    );
}

#[test]
fn the_consumer_posts_t3_acceptance_as_relayed() {
    let consumer = Consumer::new(
        "t3code-claude",
        Fake::default(),
        Registry::default(),
        NoProbe,
    );
    let session = Uuid::new_v4();
    let hint = wake_hint(session);
    let delivery = hint.wake.as_ref().unwrap().delivery_id;
    block_on(consumer.report_outcome(&hint, Outcome::Accepted));
    assert_eq!(
        consumer.server.results.borrow().as_slice(),
        &[(
            delivery,
            json!({
                "recipient_session_id":session,"recipient_generation":1,
                "container_result":{"kind":"relayed"},
            })
        )]
    );
}

#[test]
fn a_failed_frame_keeps_the_last_good_checkpoint() {
    let fake = Fake::default();
    let frames: Frames = [frame(None, 'a'), Err(Error::Protocol("bad frame"))].into();
    fake.connections
        .borrow_mut()
        .push_back(Ok(Some(FakeConn::from_frames(frames))));
    let mut consumer = Consumer::new("t3code-claude", fake, Registry::default(), NoProbe);
    assert!(block_on(consumer.connection()).is_err());
    assert_eq!(consumer.checkpoint, Some("a".repeat(59)));
}

#[test]
fn an_unpaired_issuer_waits_and_a_stale_checkpoint_restarts_at_the_head() {
    let fake = Fake::default();
    fake.connections.borrow_mut().push_back(Ok(None));
    let mut consumer = Consumer::new("agent-codex-1-codex", fake, Registry::default(), NoProbe);
    let outcome = block_on(consumer.connection());
    assert_eq!(outcome, Ok(Connected::Unpaired));
    let short = Duration::from_secs(1);
    assert_eq!(
        consumer.next_pause(outcome, short, PAUSE),
        (UNPAIRED_PAUSE, PAUSE)
    );
    consumer.checkpoint = Some("a".repeat(59));
    let stale = Err(Error::Http(reqwest_status(409)));
    assert_eq!(
        consumer.next_pause(stale, short, PAUSE),
        (PAUSE * 2, PAUSE * 2)
    );
    assert_eq!(consumer.checkpoint, None);
}

#[test]
fn failures_grow_the_pause_to_a_limit_and_a_steady_connection_resets_it() {
    let mut consumer = Consumer::new(
        "t3code-claude",
        Fake::default(),
        Registry::default(),
        NoProbe,
    );
    let short = Duration::from_secs(1);
    let mut pause = PAUSE;
    for _ in 0..10 {
        let (sleep, next) = consumer.next_pause(Err(Error::Network), short, pause);
        assert_eq!(sleep, next);
        pause = next;
    }
    assert_eq!(pause, LONGEST_PAUSE);
    assert_eq!(
        consumer.next_pause(Ok(Connected::Ended), STEADY, pause),
        (PAUSE, PAUSE)
    );
    assert_eq!(
        consumer.next_pause(Ok(Connected::Renewed), MIN_RENEW_AGE, pause),
        (Duration::ZERO, PAUSE)
    );
    assert_eq!(
        consumer.next_pause(Ok(Connected::Renewed), Duration::from_millis(10), pause),
        (PAUSE, PAUSE)
    );
}

#[test]
fn proactive_renewal_ends_before_deadline_keeps_checkpoint_and_finishes_in_flight_report() {
    let fake = Fake::default();
    *fake.inactive_delay.borrow_mut() = Some(Duration::from_millis(40));
    fake.connections.borrow_mut().push_back(Ok(Some(FakeConn {
        frames: [frame(None, 'a'), frame(Some(hint(Uuid::new_v4())), 'b')].into(),
        hang_after_frames: true,
        renew_after: Some(Duration::from_millis(20)),
        rotated: None,
    })));
    let mut consumer = Consumer::new("t3code-gemini", fake, Registry::default(), NoProbe);
    assert_eq!(block_on(consumer.connection()), Ok(Connected::Renewed));
    assert_eq!(consumer.server.inactive.borrow().len(), 1);
    assert_eq!(consumer.checkpoint, Some("b".repeat(59)));
    assert_eq!(block_on(consumer.connection()), Ok(Connected::Ended));
    assert_eq!(
        consumer.server.checkpoints.borrow()[1].as_deref(),
        Some("b".repeat(59).as_str())
    );
}

#[test]
fn rotation_watch_triggers_clean_renewal_while_genuine_network_errors_still_surface() {
    let (tx, rx) = watch::channel(0u64);
    let fake = Fake::default();
    fake.connections.borrow_mut().push_back(Ok(Some(FakeConn {
        frames: [frame(None, 'a')].into(),
        hang_after_frames: true,
        renew_after: Some(Duration::from_secs(60)),
        rotated: Some(rx),
    })));
    fake.connections.borrow_mut().push_back(Ok(Some(FakeConn {
        frames: [Err(Error::Network)].into(),
        hang_after_frames: false,
        renew_after: Some(Duration::from_secs(60)),
        rotated: None,
    })));
    let mut consumer = Consumer::new("t3code-claude", fake, Registry::default(), NoProbe);
    let outcome = block_on(async {
        let notifier = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = tx.send(1);
        });
        let first = consumer.connection().await;
        notifier.await.unwrap();
        first
    });
    assert_eq!(outcome, Ok(Connected::Renewed));
    assert_eq!(consumer.checkpoint, Some("a".repeat(59)));
    assert_eq!(block_on(consumer.connection()), Err(Error::Network));
}

#[test]
fn hint_renewal_window_ends_before_machine_rotation_and_short_expiry() {
    let rot = Duration::from_secs(240);
    let lead = Duration::from_secs(30);
    let margin = Duration::from_secs(10);
    assert_eq!(
        hint_renewal_window(Some(600), rot, lead, margin),
        (Duration::from_secs(210), Duration::from_secs(200))
    );
    assert_eq!(
        hint_renewal_window(Some(120), rot, lead, margin),
        (Duration::from_secs(30), Duration::from_secs(20))
    );
    assert_eq!(
        hint_renewal_window(Some(20), rot, lead, margin),
        (Duration::from_secs(5), Duration::ZERO)
    );
}

#[test]
fn the_route_report_names_no_note_content() {
    let live = Routed::Live(serving(), Outcome::MissingMetadata).to_string();
    assert!(live.contains("shim 42") && live.contains("provider 41"));
    assert!(Routed::Inactive.to_string().contains("sender notice"));
}

fn reqwest_status(code: u16) -> reqwest::StatusCode {
    reqwest::StatusCode::from_u16(code).unwrap()
}
