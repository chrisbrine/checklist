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

mod parents;
use parents::Parents;

const MAX_CACHED_SESSIONS: usize = 128;

/// A native conversation, optionally narrowed to a verified subagent transcript.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConversationTarget {
    pub conversation: Uuid,
    pub subagent: Option<String>,
}

impl ConversationTarget {
    pub fn root(conversation: Uuid) -> Self {
        Self {
            conversation,
            subagent: None,
        }
    }
}

pub type SessionKey = (String, String, ConversationTarget);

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

    fn discard(&self, key: &SessionKey) {
        if let Ok(mut state) = self.state.lock() {
            state.entries.remove(key);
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
    ro_locks: EnrollmentLocks,
    parents: Parents,
    parent_locks: EnrollmentLocks,
}

impl Default for SessionCache {
    fn default() -> Self {
        Self {
            cache: Cache::with_limit(MAX_CACHED_SESSIONS),
            ro_locks: EnrollmentLocks::default(),
            parents: Parents::default(),
            parent_locks: EnrollmentLocks::default(),
        }
    }
}

impl SessionCache {
    /// Check out a cached enrollment whose binding matches and refresh token is intact.
    pub fn take(&self, key: &SessionKey, expected: &BrokerBinding) -> Option<Enrollment> {
        self.cache.take(key, expected)
    }

    /// Serialize read-only CLI channels sharing the same deterministic `:ro` key so
    /// concurrent invocations reuse one enrolled session instead of racing on enrollment.
    pub async fn acquire_read_only_lease(&self, key: &SessionKey) -> Option<OwnedMutexGuard<()>> {
        if !key.1.ends_with(":ro") {
            return None;
        }
        let lock = self.ro_locks.for_key(key);
        Some(lock.lock_owned().await)
    }

    /// Serialize a root checkout with first-call parent enrollment.
    pub async fn acquire_parent_lease(&self, key: &SessionKey) -> OwnedMutexGuard<()> {
        self.parent_locks.for_key(key).lock_owned().await
    }

    /// Return the live or last cached verified root identity for this scope.
    pub fn parent_session(&self, key: &SessionKey) -> Option<Uuid> {
        self.parents.get(key).map(|(session, _)| session)
    }

    pub(crate) fn remember_parent(&self, key: &SessionKey, identity: (Uuid, i64)) {
        self.parents.remember(key, identity);
    }
}

#[derive(Default)]
struct EnrollmentLocks(Mutex<BTreeMap<SessionKey, Weak<AsyncMutex<()>>>>);

impl EnrollmentLocks {
    fn for_key(&self, key: &SessionKey) -> Arc<AsyncMutex<()>> {
        let mut locks = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        locks.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = locks.get(key).and_then(Weak::upgrade) {
            return existing;
        }
        let fresh = Arc::new(AsyncMutex::new(()));
        locks.insert(key.clone(), Arc::downgrade(&fresh));
        fresh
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
mod tests;
