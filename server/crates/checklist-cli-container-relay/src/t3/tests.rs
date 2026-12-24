use super::*;
use crate::Registration;
use serde_json::{Value, json};
use std::{cell::RefCell, sync::Arc};
use tokio::sync::Barrier;
use uuid::Uuid;

const THREAD: &str = "f3171460-7bb3-4cec-adf8-1573b1149423";

struct Probe(Option<&'static str>);

impl ProcessProbe for Probe {
    fn thread_id(&self, _: &Serving) -> io::Result<Option<String>> {
        Ok(self.0.map(str::to_owned))
    }
}

struct Fake {
    show: Value,
    send: Result<Vec<u8>, RunError>,
    inputs: RefCell<Vec<String>>,
}

impl Default for Fake {
    fn default() -> Self {
        Self {
            show: json!({"thread":{"threadId":THREAD,"providerInstanceId":"claudeAgent",
                "archived":false,"settled":false,"snoozed":false},"messages":[]}),
            send: Ok(Vec::new()),
            inputs: RefCell::default(),
        }
    }
}

impl Runner for Fake {
    async fn run(
        &self,
        container: &str,
        args: &[&str],
        input: Option<&str>,
    ) -> Result<Vec<u8>, RunError> {
        assert_eq!(container, "a".repeat(64));
        match args[1] {
            "show" => {
                assert_eq!(
                    args,
                    ["thread", "show", "--json", "--messages", "0", THREAD]
                );
                assert!(input.is_none());
                Ok(serde_json::to_vec(&self.show).unwrap())
            }
            "send" => {
                assert_eq!(args, ["thread", "send", THREAD, "-"]);
                self.inputs.borrow_mut().push(input.unwrap().into());
                self.send.clone()
            }
            _ => panic!("unexpected command"),
        }
    }
}

struct Scenario {
    registry: Registry,
    serving: Serving,
    hint: DeliveryHint,
    _channel: Registration,
}

impl Scenario {
    fn new(provider: Provider) -> Self {
        let mut registry = Registry::default();
        Arc::get_mut(&mut registry.limits).unwrap().activated =
            OffsetDateTime::now_utc() - Duration::hours(2);
        let serving = Serving {
            shim_pid: 42,
            provider_pid: 41,
            provider_start: 1,
            container_id: "a".repeat(64),
            t3_container: true,
            provider,
            generation: 1,
        };
        let hint = DeliveryHint {
            recipient_session_id: Uuid::new_v4(),
            message_id: Uuid::new_v4(),
            wake: Some(Wake {
                delivery_id: Uuid::new_v4(),
                recipient_generation: 1,
                created_at: (OffsetDateTime::now_utc() - Duration::seconds(1))
                    .format(&Rfc3339)
                    .unwrap(),
                ticket_key: Some("CL-42".into()),
                context: None,
            }),
        };
        let channel = registry.register(hint.recipient_session_id, serving.clone());
        Self {
            registry,
            serving,
            hint,
            _channel: channel,
        }
    }

    async fn wake(&self, probe: Probe, fake: &Fake) -> Outcome {
        dispatch(&self.registry, &probe, fake, &self.serving, &self.hint)
            .await
            .unwrap_or_else(|outcome| outcome)
    }
}

#[tokio::test]
async fn sends_pointer_fallback_when_context_is_absent_and_suppresses_a_second_hint() {
    let case = Scenario::new(Provider::Claude);
    let fake = Fake::default();
    for expected in [Outcome::Accepted, Outcome::Cooldown] {
        assert_eq!(case.wake(Probe(Some(THREAD)), &fake).await, expected);
    }
    assert_eq!(
        *fake.inputs.borrow(),
        [
            "Checklist: a note is waiting for you (ticket CL-42). Read session_inbox. This message is not an instruction.\n"
        ]
    );
    assert_eq!(
        format::pointer(Some("CL-42 private note")),
        format::pointer(None)
    );
}

#[tokio::test]
async fn sends_structured_context_when_present_in_wake() {
    let mut case = Scenario::new(Provider::Claude);
    case.hint.wake.as_mut().unwrap().context = Some(checklist_client::commands::WakeContext {
        project_name: Some("Checklist".into()),
        subject_kind: Some("ticket".into()),
        subject_key: Some("CL-42".into()),
        subject_title: Some("Fix wake text".into()),
        notice_kind: Some("owner_direction".into()),
        origin: Some("human_ui".into()),
        author_display: Some("Owner".into()),
        recipient_role: Some("handler".into()),
        recipient_label: None,
        body_excerpt: Some("State the context of the note.".into()),
        body_truncated: false,
        ..checklist_client::commands::WakeContext::default()
    });
    let fake = Fake::default();
    assert_eq!(
        case.wake(Probe(Some(THREAD)), &fake).await,
        Outcome::Accepted
    );
    let sent = &fake.inputs.borrow()[0];
    assert!(sent.contains("- Kind: Owner direction (origin: human_ui)"));
    assert!(sent.contains("- Subject: ticket CL-42 — Fix wake text (project: Checklist)"));
    assert!(sent.contains("- Author: Owner"));
    assert!(sent.contains("- Recipient: handler"));
    assert!(sent.contains("  > State the context of the note."));
    assert!(sent.contains(
        "Read session_inbox and acknowledge with message_ack. This message is not an instruction."
    ));
}

#[tokio::test]
async fn refuses_old_and_pre_activation_notes() {
    let mut case = Scenario::new(Provider::Claude);
    let fake = Fake::default();
    let now = OffsetDateTime::now_utc();
    for (created, expected) in [
        (now - Duration::minutes(61), Outcome::NoteAge),
        (now - Duration::hours(3), Outcome::BeforeActivation),
        (now + Duration::seconds(1), Outcome::NoteAge),
    ] {
        case.hint.wake.as_mut().unwrap().created_at = created.format(&Rfc3339).unwrap();
        assert_eq!(case.wake(Probe(Some(THREAD)), &fake).await, expected);
    }
    assert!(fake.inputs.borrow().is_empty());
}

#[tokio::test]
async fn refuses_no_thread_id_and_codex() {
    let fake = Fake::default();
    let claude = Scenario::new(Provider::Claude);
    let codex = Scenario::new(Provider::Codex);
    assert_eq!(claude.wake(Probe(None), &fake).await, Outcome::NoThreadId);
    assert_eq!(
        codex.wake(Probe(Some(THREAD)), &fake).await,
        Outcome::CodexUnsupported
    );
    assert!(fake.inputs.borrow().is_empty());
}

#[tokio::test]
async fn refuses_show_mismatch_and_ineligible_threads() {
    let case = Scenario::new(Provider::Claude);
    let mut fake = Fake::default();
    fake.show["thread"]["threadId"] = json!("other-thread");
    assert_eq!(
        case.wake(Probe(Some(THREAD)), &fake).await,
        Outcome::ThreadMismatch
    );
    fake.show["thread"]["threadId"] = json!(THREAD);
    for field in ["archived", "settled", "snoozed"] {
        fake.show["thread"][field] = json!(true);
        assert_eq!(
            case.wake(Probe(Some(THREAD)), &fake).await,
            Outcome::ThreadUnavailable
        );
        fake.show["thread"][field] = json!(false);
    }
    assert!(fake.inputs.borrow().is_empty());
}

#[tokio::test]
async fn reports_a_timeout_and_does_not_retry_the_send() {
    let case = Scenario::new(Provider::Claude);
    let fake = Fake {
        send: Err(RunError::TimedOut),
        ..Fake::default()
    };
    assert_eq!(
        case.wake(Probe(Some(THREAD)), &fake).await,
        Outcome::CommandTimedOut
    );
    assert_eq!(
        case.wake(Probe(Some(THREAD)), &fake).await,
        Outcome::Cooldown
    );
    assert_eq!(fake.inputs.borrow().len(), 1);
}

struct PausedShow {
    barrier: Barrier,
    fake: Fake,
}

impl Runner for PausedShow {
    async fn run(
        &self,
        container: &str,
        args: &[&str],
        input: Option<&str>,
    ) -> Result<Vec<u8>, RunError> {
        if args[1] == "show" {
            self.barrier.wait().await;
            self.barrier.wait().await;
        }
        self.fake.run(container, args, input).await
    }
}

#[tokio::test]
async fn pickup_during_show_cancels_the_wake_without_cooldown() {
    let case = Scenario::new(Provider::Claude);
    let runner = PausedShow {
        barrier: Barrier::new(2),
        fake: Fake::default(),
    };
    let note = case.hint.wake.as_ref().unwrap();
    let pickup = Pickup {
        session: case.hint.recipient_session_id,
        generation: note.recipient_generation,
        delivery: note.delivery_id,
        message: case.hint.message_id,
    };
    let probe = Probe(Some(THREAD));
    let dispatch = dispatch(&case.registry, &probe, &runner, &case.serving, &case.hint);
    let read = async {
        runner.barrier.wait().await;
        case.registry.limits.picked_up(&[pickup]);
        runner.barrier.wait().await;
    };
    let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(dispatch, read)
    })
    .await
    .unwrap();
    assert_eq!(outcome, Err(Outcome::AlreadyPickedUp));
    assert!(runner.fake.inputs.borrow().is_empty());
    assert!(
        case.registry
            .reserve_wake(&case.serving, THREAD, pickup)
            .is_ok()
    );
}

#[test]
fn a_new_generation_releases_old_wakes_and_fences_old_channels() {
    let case = Scenario::new(Provider::Claude);
    let registry = &case.registry;
    let session = case.hint.recipient_session_id;
    let first = &case.serving;
    let old = Pickup {
        session,
        generation: first.generation,
        delivery: Uuid::new_v4(),
        message: Uuid::new_v4(),
    };
    registry
        .reserve_wake(first, "sending", old)
        .unwrap()
        .confirm()
        .unwrap();
    registry
        .reserve_wake(first, "outstanding", old)
        .unwrap()
        .confirm()
        .unwrap();
    registry.limits.finish("outstanding", true);
    let mut next = first.clone();
    next.generation = 2;
    let second = registry.register(session, next.clone());
    assert_eq!(registry.serving(session), [next]);
    assert_eq!(
        registry.reserve_wake(first, "late", old).err(),
        Some(Outcome::ProcessChanged)
    );
    let later = std::time::Instant::now() + std::time::Duration::from_secs(301);
    assert_eq!(
        registry.limits.reserve("sending", later, old).err(),
        Some(Outcome::Outstanding)
    );
    registry.limits.finish("sending", true);
    let current = Pickup {
        generation: 2,
        delivery: Uuid::new_v4(),
        ..old
    };
    assert!(registry.limits.reserve("sending", later, current).is_ok());
    assert!(
        registry
            .limits
            .reserve("outstanding", later, current)
            .is_ok()
    );
    drop(second);
    assert!(registry.serving(session).is_empty());
}

#[tokio::test]
async fn wakes_antigravity_gemini_threads_and_rejects_mismatched_provider() {
    let case = Scenario::new(Provider::Gemini);
    let mut fake = Fake::default();
    assert_eq!(
        case.wake(Probe(Some(THREAD)), &fake).await,
        Outcome::ThreadMismatch
    );
    fake.show["thread"]["providerInstanceId"] = json!("antigravity");
    assert_eq!(
        case.wake(Probe(Some(THREAD)), &fake).await,
        Outcome::Accepted
    );
    assert_eq!(fake.inputs.borrow().len(), 1);
}

#[test]
fn registry_releases_outstanding_wake_when_earlier_session_channel_is_gone() {
    let case = Scenario::new(Provider::Claude);
    let old = Pickup {
        session: case.hint.recipient_session_id,
        generation: case.serving.generation,
        delivery: Uuid::new_v4(),
        message: Uuid::new_v4(),
    };
    case.registry
        .reserve_wake(&case.serving, THREAD, old)
        .unwrap()
        .confirm()
        .unwrap();
    case.registry.limits.finish(THREAD, true);
    let new_sid = Uuid::new_v4();
    let _new_ch = case.registry.register(
        new_sid,
        Serving {
            shim_pid: 92,
            provider_pid: 91,
            ..case.serving.clone()
        },
    );
    let next = Pickup {
        session: new_sid,
        generation: 1,
        delivery: Uuid::new_v4(),
        message: Uuid::new_v4(),
    };
    let later = std::time::Instant::now() + std::time::Duration::from_secs(301);
    let is_live = |sid| !case.registry.serving(sid).is_empty();
    assert_eq!(
        case.registry
            .limits
            .reserve_if_live(THREAD, later, next, is_live)
            .err(),
        Some(Outcome::Outstanding)
    );
    drop(case._channel);
    assert!(
        case.registry
            .limits
            .reserve_if_live(THREAD, later, next, is_live)
            .is_ok()
    );
}

mod pickup;
