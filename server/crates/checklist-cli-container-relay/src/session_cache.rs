//! Per-issuer cache of verified conversation enrollments across channel reconnects.
//!
//! Each channel checks out its conversation's enrollment exclusively so concurrent
//! channels never race on a single-use refresh token. Normal channel close returns
//! the latest rotated enrollment; revoked or refresh-interrupted sessions are dropped.

use checklist_client::commands::{BrokerBinding, Enrollment};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};
use uuid::Uuid;

const MAX_CACHED_SESSIONS: usize = 128;

pub type SessionKey = (String, String, Uuid);

trait ReusableSession {
    fn binding(&self) -> &BrokerBinding;
    fn has_refresh(&self) -> bool;
    fn generation(&self) -> u64;
}

impl ReusableSession for Enrollment {
    fn binding(&self) -> &BrokerBinding {
        &self.binding
    }

    fn has_refresh(&self) -> bool {
        Enrollment::has_refresh(self)
    }

    fn generation(&self) -> u64 {
        self.recipient_identity().1.parse().unwrap_or(0)
    }
}

struct CachedEntry<T> {
    session: T,
    touched: u64,
}

struct CacheState<T> {
    entries: BTreeMap<SessionKey, CachedEntry<T>>,
    clock: u64,
}

struct Cache<T> {
    state: Mutex<CacheState<T>>,
    limit: usize,
}

impl<T: ReusableSession> Cache<T> {
    fn with_limit(limit: usize) -> Self {
        let state = CacheState {
            entries: BTreeMap::new(),
            clock: 0,
        };
        Self {
            state: Mutex::new(state),
            limit: limit.max(1),
        }
    }

    fn take(&self, key: &SessionKey, expected: &BrokerBinding) -> Option<T> {
        let mut state = self.state.lock().ok()?;
        let entry = state.entries.remove(key)?;
        if entry.session.has_refresh() && entry.session.binding() == expected {
            Some(entry.session)
        } else {
            None
        }
    }

    fn put(&self, key: SessionKey, session: T) {
        if !session.has_refresh() {
            return;
        }
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if let Some(existing) = state.entries.get(&key)
            && existing.session.generation() > session.generation()
        {
            return;
        }
        if !state.entries.contains_key(&key) && state.entries.len() >= self.limit {
            evict_oldest(&mut state.entries);
        }
        state.clock = state.clock.saturating_add(1);
        let touched = state.clock;
        state.entries.insert(key, CachedEntry { session, touched });
    }
}

/// Exclusive per-issuer enrollment cache shared across channels.
pub struct SessionCache {
    cache: Cache<Enrollment>,
    ro_locks: Mutex<BTreeMap<SessionKey, Weak<AsyncMutex<()>>>>,
}

impl Default for SessionCache {
    fn default() -> Self {
        Self {
            cache: Cache::with_limit(MAX_CACHED_SESSIONS),
            ro_locks: Mutex::new(BTreeMap::new()),
        }
    }
}

impl SessionCache {
    /// Check out a cached enrollment whose binding matches and refresh token is intact.
    pub fn take(&self, key: &SessionKey, expected: &BrokerBinding) -> Option<Enrollment> {
        self.cache.take(key, expected)
    }

    /// Return a valid enrollment when its channel closes normally.
    pub fn put(&self, key: SessionKey, session: Enrollment) {
        self.cache.put(key, session);
    }

    /// Serialize read-only CLI channels sharing the same deterministic `:ro` key so
    /// concurrent invocations reuse one enrolled session instead of racing on enrollment.
    pub async fn acquire_read_only_lease(&self, key: &SessionKey) -> Option<OwnedMutexGuard<()>> {
        if !key.1.ends_with(":ro") {
            return None;
        }
        let lock = self.read_only_lock(key)?;
        Some(lock.lock_owned().await)
    }

    fn read_only_lock(&self, key: &SessionKey) -> Option<Arc<AsyncMutex<()>>> {
        let mut locks = self.ro_locks.lock().ok()?;
        locks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = locks.get(key).and_then(Weak::upgrade) {
            return Some(existing);
        }
        let fresh = Arc::new(AsyncMutex::new(()));
        locks.insert(key.clone(), Arc::downgrade(&fresh));
        Some(fresh)
    }
}

fn evict_oldest<T>(entries: &mut BTreeMap<SessionKey, CachedEntry<T>>) {
    let oldest = entries
        .iter()
        .min_by_key(|(_, entry)| entry.touched)
        .map(|(key, _)| key.clone());
    if let Some(key) = oldest {
        entries.remove(&key);
    }
}

#[cfg(test)]
mod tests {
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
        let key = ("/workspaces/app".into(), "claude_container".into(), conv);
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
        let k1 = ("/workspaces/app".into(), "claude_container".into(), c1);
        let k2 = ("/workspaces/app".into(), "claude_container".into(), c2);
        let k3 = ("/workspaces/app".into(), "claude_container".into(), c3);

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
        let rw_key = ("/workspaces/app".into(), "claude_container".into(), conv);
        let ro_key = ("/workspaces/app".into(), "claude_container:ro".into(), conv);
        assert!(cache.acquire_read_only_lease(&rw_key).await.is_none());

        let first = cache.acquire_read_only_lease(&ro_key).await.unwrap();
        let second_cache = Arc::clone(&cache);
        let second_key = ro_key.clone();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let waiter = tokio::spawn(await_read_only_lease(second_cache, second_key, tx));
        tokio::task::yield_now().await;
        assert!(rx.try_recv().is_err(), "second :ro caller must wait for first lease");
        drop(first);
        rx.await.unwrap();
        waiter.await.unwrap();
    }

    async fn await_read_only_lease(cache: Arc<SessionCache>, key: SessionKey, tx: tokio::sync::oneshot::Sender<()>) {
        let _guard = cache.acquire_read_only_lease(&key).await.unwrap();
        let _ = tx.send(());
    }
}
