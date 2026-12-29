use super::*;
use crate::{
    SessionCache, SessionKey,
    catalog::tests::{Dir, deep_comparisons},
};
use std::sync::Mutex;

#[tokio::test]
async fn keeps_root_and_each_subagent_in_separate_broker_entries() {
    let mut host = Fake::default();
    let calls = [
        Some("agent-one"),
        None,
        Some("agent-two"),
        Some("agent-one"),
    ];
    let requests = calls
        .iter()
        .enumerate()
        .map(|(index, subagent)| {
            let mut call = request(index as u64 + 1, "tools/call", Some(A));
            call["params"]["_meta"]["subagent"] = json!(subagent);
            call
        })
        .collect();
    let replies = drive(&mut host, requests).await;
    assert_eq!(host.enrolls.len(), 3);
    assert_eq!(host.exchanges, 4);
    for (reply, subagent) in replies.iter().zip(calls) {
        assert_eq!(reply["result"]["conversation"], A);
        assert_eq!(reply["result"]["subagent"], json!(subagent));
    }
}

#[test]
fn shared_capacity_keeps_children_of_held_conversations() {
    let root = Uuid::new_v4();
    let host = Fake {
        inventories: RefCell::new([BTreeSet::from([root])].into()),
        ..Fake::default()
    };
    let mut entries = (0..CONVERSATION_LIMIT)
        .map(|i| {
            let target = ConversationTarget {
                conversation: if i == 0 { root } else { Uuid::new_v4() },
                subagent: Some(format!("agent-{i}")),
            };
            (
                target.clone(),
                Enrolled {
                    session: target,
                    tools: Tools::default(),
                    discovered: 0,
                },
            )
        })
        .collect();
    assert_eq!(capacity_failure(&host, &mut entries, Instant::now()), None);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries.keys().next().unwrap().conversation, root);
}

#[tokio::test]
async fn full_channel_reports_an_enrollment_diagnostic_and_keeps_serving_existing_threads() {
    let mut requests = full_channel_requests();
    requests.push(conversation_call(99, 1));
    let mut host = Fake::default();
    let replies = drive(&mut host, requests).await;

    let refused = &replies[CONVERSATION_LIMIT];
    assert_enrollment_diagnostic(refused);
    assert_eq!(host.enrolls.len(), CONVERSATION_LIMIT);
    let extra = ConversationTarget::root(Uuid::from_u128((CONVERSATION_LIMIT + 1) as u128));
    assert!(!host.enrolls.contains(&extra));
    assert_eq!(host.exchanges, CONVERSATION_LIMIT + 1);
    assert_eq!(host.forwarded.len(), CONVERSATION_LIMIT + 1);
}

#[tokio::test]
async fn full_shared_channel_preserves_live_and_replay_entries_and_allows_resume() {
    let last = CONVERSATION_LIMIT + 1;
    let mut requests = full_channel_requests();
    requests.extend([
        conversation_call(101, last),
        conversation_call(102, last),
        conversation_call(103, 3),
        conversation_call(104, 1),
        conversation_call(105, 2),
    ]);
    let held = |detached: &[usize]| {
        (1..=last)
            .filter(|n| !detached.contains(n))
            .map(|n| Uuid::from_u128(n as u128))
            .collect()
    };
    let mut host = Fake {
        inventories: RefCell::new([held(&[]), held(&[1]), held(&[1, 2]), held(&[3])].into()),
        replay: [Uuid::from_u128(1)].into(),
        ..Fake::default()
    };
    let replies = drive(&mut host, requests).await;
    assert_eq!(replies.len(), last + 5);
    assert_enrollment_diagnostic(&replies[CONVERSATION_LIMIT]);
    assert_enrollment_diagnostic(&replies[last]);
    let resumed = [last, 3, 1, 2].map(|n| Uuid::from_u128(n as u128));
    for (reply, thread) in replies[last + 1..].iter().zip(resumed) {
        assert_eq!(reply["result"]["conversation"], thread.to_string());
    }
    assert_eq!(
        &host.enrolls[CONVERSATION_LIMIT..],
        &[resumed[0], resumed[3]].map(ConversationTarget::root)
    );
    assert!(host.revoked.is_empty());
    assert!(host.inventories.borrow().is_empty());
    assert_eq!(host.exchanges, CONVERSATION_LIMIT + 4);
    assert_eq!(host.forwarded.len(), CONVERSATION_LIMIT + 4);
}

#[test]
fn capacity_diagnostics_report_exact_held_and_detached_replay_counts() {
    let ids: Vec<Uuid> = (1..=CONVERSATION_LIMIT)
        .map(|n| Uuid::from_u128(n as u128))
        .collect();
    let mut entries = enrolled_map(&ids);
    let host = Fake::default();
    assert_eq!(
        capacity_failure(&host, &mut entries, Instant::now()).as_deref(),
        Some("rollout inventory unavailable")
    );
    assert_eq!(entries.len(), CONVERSATION_LIMIT);

    let held_all: BTreeSet<Uuid> = ids.iter().copied().collect();
    let held_minus_two: BTreeSet<Uuid> = ids[2..].iter().copied().collect();
    let held_minus_three: BTreeSet<Uuid> = ids[3..].iter().copied().collect();
    let host = Fake {
        inventories: RefCell::new([held_all, held_minus_two, held_minus_three].into()),
        replay: [ids[0], ids[1]].into(),
        ..Fake::default()
    };
    assert_eq!(
        capacity_failure(&host, &mut entries, Instant::now()).as_deref(),
        Some(format!("held={CONVERSATION_LIMIT}, detached_replay=0").as_str())
    );
    let mixed = capacity_failure(&host, &mut entries, Instant::now()).unwrap();
    assert_eq!(
        mixed,
        format!("held={}, detached_replay=2", CONVERSATION_LIMIT - 2)
    );
    assert!(!mixed.contains('/'));
    assert_eq!(capacity_failure(&host, &mut entries, Instant::now()), None);
    assert_eq!(entries.len(), CONVERSATION_LIMIT - 1);
    assert!(!entries.contains_key(&ConversationTarget::root(ids[2])));
}

#[tokio::test]
async fn capacity_eviction_returns_session_for_identity_preserving_resume() {
    let last = CONVERSATION_LIMIT + 1;
    let mut requests = full_channel_requests();
    requests.extend([conversation_call(101, last), conversation_call(102, 2)]);
    let held = |detached: &[usize]| -> BTreeSet<Uuid> {
        (1..=last)
            .filter(|n| !detached.contains(n))
            .map(|n| Uuid::from_u128(n as u128))
            .collect()
    };
    let mut host = ResumingHost {
        inventories: RefCell::new([held(&[]), held(&[2]), held(&[3])].into()),
        ..ResumingHost::default()
    };
    let replies = drive_resuming(&mut host, requests).await;
    assert_enrollment_diagnostic(&replies[CONVERSATION_LIMIT]);
    assert_eq!(
        replies[last]["result"]["conversation"],
        Uuid::from_u128(last as u128).to_string()
    );
    let original_id = &replies[1]["result"]["session_id"];
    let original_gen = &replies[1]["result"]["generation"];
    assert_eq!(&replies[last + 1]["result"]["session_id"], original_id);
    assert_eq!(&replies[last + 1]["result"]["generation"], original_gen);
    let key_two = session_key(&ConversationTarget::root(Uuid::from_u128(2)));
    assert_eq!(
        host.sessions
            .parent_session(&key_two)
            .map(|id| id.to_string()),
        original_id.as_str().map(str::to_owned)
    );
    assert!(host.inventories.borrow().is_empty());
    assert_eq!(host.fresh_enrolls, CONVERSATION_LIMIT + 1);
    assert_eq!(host.resumed_enrolls, 1);
    assert_eq!(host.exchanges, CONVERSATION_LIMIT + 2);
}

fn enrolled_map(ids: &[Uuid]) -> BTreeMap<ConversationTarget, Enrolled<ConversationTarget>> {
    ids.iter()
        .map(|&id| {
            let target = ConversationTarget::root(id);
            let entry = Enrolled {
                session: target.clone(),
                tools: Tools::default(),
                discovered: 0,
            };
            (target, entry)
        })
        .collect()
}

fn session_key(target: &ConversationTarget) -> SessionKey {
    (WORKSPACE.into(), "codex_container".into(), target.clone())
}

struct CachedSlot {
    target: ConversationTarget,
    session_id: Uuid,
    generation: i64,
    returned: Arc<Mutex<BTreeMap<ConversationTarget, (Uuid, i64)>>>,
    revoked: bool,
}

impl Drop for CachedSlot {
    fn drop(&mut self) {
        if !self.revoked {
            self.returned
                .lock()
                .unwrap()
                .insert(self.target.clone(), (self.session_id, self.generation));
        }
    }
}

#[derive(Default)]
struct ResumingHost {
    inventories: RefCell<VecDeque<BTreeSet<Uuid>>>,
    sessions: SessionCache,
    returned: Arc<Mutex<BTreeMap<ConversationTarget, (Uuid, i64)>>>,
    fresh_enrolls: usize,
    resumed_enrolls: usize,
    exchanges: usize,
}

impl Host for ResumingHost {
    type Session = CachedSlot;

    async fn conversation(&self, request: &Value) -> Result<ConversationTarget, Refusal> {
        let id = request["params"]["_meta"]["conversation"]
            .as_str()
            .and_then(|value| Uuid::parse_str(value).ok())
            .ok_or(Refusal::NoSessionId)?;
        Ok(ConversationTarget::root(id))
    }

    async fn recheck(&self) -> Result<(), Refusal> {
        Ok(())
    }

    fn close(&self) {}

    fn stored_catalog(&self) -> Tools {
        Tools::default()
    }

    fn git_capture_available(&self) -> bool {
        false
    }

    fn held_conversations(&self, _deadline: Instant) -> Option<BTreeSet<Uuid>> {
        self.inventories.borrow_mut().pop_front()
    }

    fn can_release_checkout(&self, _session: &mut CachedSlot) -> bool {
        true
    }

    async fn enroll(
        &mut self,
        conversation: &ConversationTarget,
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        _window: (&Value, Instant),
    ) -> io::Result<Enrollment<CachedSlot>> {
        let key = session_key(conversation);
        let (session_id, generation) = match self.returned.lock().unwrap().remove(conversation) {
            Some(cached) => {
                self.resumed_enrolls += 1;
                cached
            }
            None => {
                self.fresh_enrolls += 1;
                let fresh = (Uuid::new_v4(), 7);
                self.sessions.remember_parent(&key, fresh);
                fresh
            }
        };
        let slot = CachedSlot {
            target: conversation.clone(),
            session_id,
            generation,
            returned: Arc::clone(&self.returned),
            revoked: false,
        };
        Ok(BeforeDispatch::Finished(Ok((slot, Tools::default()))))
    }

    async fn exchange(
        &mut self,
        session: &mut CachedSlot,
        _io: &mut BrokerIo<'_, impl AsyncBufRead + Unpin, impl AsyncWrite + Unpin>,
        request: Value,
        _deadline: Instant,
    ) -> io::Result<Option<BrokerReply>> {
        self.exchanges += 1;
        let reply = json!({
            "jsonrpc": "2.0",
            "id": request["id"],
            "result": {
                "conversation": session.target.conversation,
                "session_id": session.session_id,
                "generation": session.generation,
                "structuredContent": {}
            }
        });
        Ok(Some((reply, Disposition::Continue)))
    }

    fn revoke(&mut self, session: &mut CachedSlot) {
        session.revoked = true;
        self.sessions.forget_parent(
            &session_key(&session.target),
            (session.session_id, session.generation),
        );
    }
}

async fn drive_resuming(host: &mut ResumingHost, requests: Vec<Value>) -> Vec<Value> {
    let (front, back) = duplex(64 * 1024);
    let broker = async move {
        let (reader, mut writer) = tokio::io::split(back);
        serve(host, ORIGIN, &mut BufReader::new(reader), &mut writer).await
    };
    let (replies, served) = tokio::join!(front_end(front, requests), broker);
    served.unwrap();
    replies
}

fn full_channel_requests() -> Vec<Value> {
    (1..=CONVERSATION_LIMIT + 1)
        .map(|n| conversation_call(n as u64, n))
        .collect()
}

fn conversation_call(id: u64, number: usize) -> Value {
    let thread = Uuid::from_u128(number as u128).to_string();
    request(id, "tools/call", Some(&thread))
}

/// The production path: each enrollment discovers a new `Vec`, which the relay interns
/// once while it stores it (`resume_or_enroll` calls `Catalogs::remember`); the container
/// host adds `workspace_bind`, and the broker keeps that shared copy as it is.
#[tokio::test]
async fn each_enrollment_compares_its_catalog_once_and_the_broker_keeps_the_stored_copy() {
    let dir = Dir::new();
    let ticket_get = format!("ticket_get_{}", Uuid::new_v4());
    let discovered = vec![
        json!({"name": ticket_get, "annotations": {"readOnlyHint": true}}),
        json!({"name": "task_create", "annotations": {"readOnlyHint": false}}),
    ];
    let mut host = Fake {
        discovered: vec![discovered.clone()],
        catalogs: Some(Catalogs::open(&dir.0, dir.uid())),
        host_tools: vec![crate::workspace_bind::schema()],
        ..Fake::default()
    };
    let compared = deep_comparisons();
    let replies = drive(
        &mut host,
        vec![
            conversation_call(1, 1),
            conversation_call(2, 2),
            conversation_call(3, 3),
            request(4, "tools/list", None),
        ],
    )
    .await;
    // The first catalog is new; each later enrollment compares it once, never twice.
    assert_eq!(deep_comparisons() - compared, 2);
    let stored = host.catalogs.as_ref().unwrap().get(WORKSPACE);
    assert_eq!(*stored, discovered);
    assert_eq!(host.handed.len(), 3);
    assert!(host.handed.iter().all(|kept| Arc::ptr_eq(kept, &stored)));
    assert_eq!(
        names(&replies[3]),
        [
            "service_info",
            "project_workspace_bind",
            "task_create",
            &ticket_get
        ]
    );
}
