use super::*;
use serde_json::json;

#[derive(Clone, PartialEq, Eq)]
struct FakeEnrollment {
    binding: BrokerBinding,
    refresh: bool,
    generation: u64,
}

impl ReusableSession for FakeEnrollment {
    fn binding(&self) -> &BrokerBinding {
        &self.binding
    }
    fn has_refresh(&self) -> bool {
        self.refresh
    }
    fn generation(&self) -> u64 {
        self.generation
    }
}

fn binding(conversation: Uuid, capability: &str) -> BrokerBinding {
    serde_json::from_value(json!({
        "provider": "claude",
        "native_installation": "nalgrove-t3code-claude",
        "conversation": conversation.hyphenated().to_string(),
        "subagent": null,
        "parent_session": null,
        "workspace_id": "workspace-1",
        "root_ref": "root-1",
        "root_fingerprint": "ab".repeat(32),
        "binding_scope": "claude_container",
        "roles": ["worker"],
        "capabilities": [capability],
    }))
    .unwrap()
}

fn fake(conversation: Uuid, capability: &str, generation: u64, refresh: bool) -> FakeEnrollment {
    FakeEnrollment {
        binding: binding(conversation, capability),
        refresh,
        generation,
    }
}

#[test]
fn checkout_is_exclusive_and_requires_matching_binding_and_refresh() {
    let cache = Cache::with_limit(4);
    let conv = Uuid::new_v4();
    let key = (
        "/workspaces/app".into(),
        "claude_container".into(),
        ConversationTarget::root(conv),
    );
    let expected = binding(conv, "full");

    cache.put(key.clone(), fake(conv, "full", 1, true));
    let first = cache.take(&key, &expected);
    assert_eq!(first.as_ref().map(|e| e.generation), Some(1));
    assert!(cache.take(&key, &expected).is_none());

    cache.put(key.clone(), first.unwrap());
    let mismatched = binding(conv, "read_only");
    assert!(cache.take(&key, &mismatched).is_none());
    assert!(cache.take(&key, &expected).is_none());

    cache.put(key.clone(), fake(conv, "full", 2, false));
    assert!(cache.take(&key, &expected).is_none());
}

#[test]
fn newer_generation_wins_and_capacity_evicts_oldest() {
    let cache = Cache::with_limit(2);
    let c1 = Uuid::new_v4();
    let c2 = Uuid::new_v4();
    let c3 = Uuid::new_v4();
    let k1 = (
        "/workspaces/app".into(),
        "claude_container".into(),
        ConversationTarget::root(c1),
    );
    let k2 = (
        "/workspaces/app".into(),
        "claude_container".into(),
        ConversationTarget::root(c2),
    );
    let k3 = (
        "/workspaces/app".into(),
        "claude_container".into(),
        ConversationTarget::root(c3),
    );

    cache.put(k1.clone(), fake(c1, "full", 5, true));
    cache.put(k1.clone(), fake(c1, "full", 4, true));
    assert_eq!(cache.take(&k1, &binding(c1, "full")).unwrap().generation, 5);

    cache.put(k1.clone(), fake(c1, "full", 5, true));
    cache.put(k2.clone(), fake(c2, "full", 1, true));
    cache.put(k3.clone(), fake(c3, "full", 1, true));
    assert!(cache.take(&k1, &binding(c1, "full")).is_none());
    assert!(cache.take(&k2, &binding(c2, "full")).is_some());
    assert!(cache.take(&k3, &binding(c3, "full")).is_some());
}

#[tokio::test]
async fn read_only_lease_serializes_same_key_and_skips_persistent_channels() {
    let cache = Arc::new(SessionCache::default());
    let conv = Uuid::new_v4();
    let rw_key = (
        "/workspaces/app".into(),
        "claude_container".into(),
        ConversationTarget::root(conv),
    );
    let ro_key = (
        "/workspaces/app".into(),
        "claude_container:ro".into(),
        ConversationTarget::root(conv),
    );
    assert!(cache.acquire_read_only_lease(&rw_key).await.is_none());

    let first = cache.acquire_read_only_lease(&ro_key).await.unwrap();
    let second_cache = Arc::clone(&cache);
    let second_key = ro_key.clone();
    let (tx, mut rx) = tokio::sync::oneshot::channel();
    let waiter = tokio::spawn(await_read_only_lease(second_cache, second_key, tx));
    tokio::task::yield_now().await;
    assert!(
        rx.try_recv().is_err(),
        "second :ro caller must wait for first lease"
    );
    drop(first);
    rx.await.unwrap();
    waiter.await.unwrap();
}

async fn await_read_only_lease(
    cache: Arc<SessionCache>,
    key: SessionKey,
    tx: tokio::sync::oneshot::Sender<()>,
) {
    let _guard = cache.acquire_read_only_lease(&key).await.unwrap();
    let _ = tx.send(());
}

#[test]
fn cache_separates_root_and_children_sharing_the_workspace_and_conversation() {
    let cache = Cache::with_limit(4);
    let conversation = Uuid::new_v4();
    let key = |subagent| {
        (
            "/workspaces/app".into(),
            "claude_container".into(),
            ConversationTarget {
                conversation,
                subagent,
            },
        )
    };
    let root = fake(conversation, "full", 1, true);
    let mut first = fake(conversation, "full", 2, true);
    first.binding.parent_session = Some(Uuid::new_v4().to_string());
    first.binding.subagent = Some("agent-one".into());
    let mut second = first.clone();
    second.binding.subagent = Some("agent-two".into());
    second.generation = 3;
    for session in [root, first, second] {
        let target = key(session.binding.subagent.clone());
        cache.put(target, session.clone());
    }
    for (subagent, generation) in [(None, 1), (Some("agent-one"), 2), (Some("agent-two"), 3)] {
        let target = key(subagent.map(str::to_owned));
        let stored = cache.state.lock().unwrap().entries[&target]
            .session
            .binding
            .clone();
        assert_eq!(cache.take(&target, &stored).unwrap().generation, generation);
    }
}

#[test]
fn revoking_a_root_only_clears_the_matching_verified_generation() {
    let cache = SessionCache::default();
    let conversation = Uuid::new_v4();
    let key = (
        "app".into(),
        "claude_container".into(),
        ConversationTarget::root(conversation),
    );
    let session = Uuid::new_v4();
    cache.remember_parent(&key, (session, 2));
    cache.remember_parent(&key, (Uuid::new_v4(), 1));
    cache.forget_parent(&key, (session, 1));
    assert_eq!(cache.parent_session(&key), Some(session));
    cache.forget_parent(&key, (session, 2));
    assert_eq!(cache.parent_session(&key), None);
}

fn root_key() -> SessionKey {
    (
        "app".into(),
        "claude_container".into(),
        ConversationTarget::root(Uuid::new_v4()),
    )
}

#[tokio::test]
async fn child_waits_for_verified_parent_enrollment() {
    let cache = SessionCache::default();
    let parent = Uuid::new_v4();
    let key = root_key();
    let lease = cache.acquire_parent_lease(&key).await;
    let (before, mut received) = tokio::sync::oneshot::channel();
    let mut pending = std::pin::pin!(cache.enroll_child(
        &key,
        || async {
            before.send(()).unwrap();
            Ok::<_, &str>(parent)
        },
        |id| async move { Ok(id) },
        |_| true,
    ));
    tokio::select! {
        biased;
        _ = &mut pending => panic!("parent enrollment bypassed the root lease"),
        _ = tokio::task::yield_now() => {}
    }
    assert!(received.try_recv().is_err());
    drop(lease);
    assert_eq!(pending.await, Ok(parent));
    received.await.unwrap();
}

#[tokio::test]
async fn child_cannot_get_a_parent_id_when_bootstrap_refuses() {
    let cache = SessionCache::default();
    let key = root_key();
    let failed = cache
        .enroll_child(
            &key,
            || async { Err("parent enrollment refused") },
            |_| -> std::future::Ready<Result<(), &str>> {
                panic!("child enrolled without a parent")
            },
            |_| true,
        )
        .await;
    assert_eq!(failed, Err("parent enrollment refused"));
    assert_eq!(cache.parent_session(&key), None);
}

#[tokio::test]
async fn child_retries_once_with_a_fresh_root_after_cached_parent_refusal() {
    let cache = SessionCache::default();
    let key = root_key();
    let stale = Uuid::new_v4();
    let fresh = Uuid::new_v4();
    cache.remember_parent(&key, (stale, 5));
    let mut attempts = Vec::new();
    let bootstrap = || async {
        assert_eq!(cache.parent_session(&key), None);
        cache.remember_parent(&key, (fresh, 1));
        Ok(fresh)
    };
    let mut try_child = |parent| {
        attempts.push(parent);
        std::future::ready((parent != stale).then_some(parent).ok_or("revoked parent"))
    };
    let result = cache
        .enroll_child(&key, bootstrap, &mut try_child, |e| *e == "revoked parent")
        .await;
    assert_eq!(attempts, [stale, fresh]);
    assert_eq!(result, Ok(fresh));
    assert_eq!(cache.parent_session(&key), Some(fresh));
}

#[tokio::test]
async fn unrelated_child_failure_preserves_healthy_cached_parent() {
    let cache = SessionCache::default();
    let key = root_key();
    let parent = Uuid::new_v4();
    cache.remember_parent(&key, (parent, 3));
    let mut attempts = 0usize;
    let bootstrap = || async { panic!("healthy cached parent should not re-bootstrap") };
    let mut try_child = |id| {
        attempts += 1;
        assert_eq!(id, parent);
        std::future::ready(Err::<Uuid, _>("tool_catalog: temporary failure"))
    };
    let result = cache
        .enroll_child(&key, bootstrap, &mut try_child, |e| *e == "revoked parent")
        .await;
    assert_eq!(attempts, 1);
    assert_eq!(result, Err("tool_catalog: temporary failure"));
    assert_eq!(cache.parent_session(&key), Some(parent));
}
