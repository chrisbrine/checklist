//! Verified root identities shared by child enrollments on the same issuer.

use super::{Enrollment, SessionCache, SessionKey};
use std::{collections::BTreeMap, sync::Mutex, time::Instant};
use uuid::Uuid;

const MAX_PARENTS: usize = 1024;

#[derive(Default)]
pub(super) struct Parents(Mutex<BTreeMap<SessionKey, Parent>>);

struct Parent {
    identity: (Uuid, i64),
    touched: Instant,
}

impl SessionCache {
    /// Enroll a child with a verified root. Only when a cached root fails with a
    /// stale-parent error, clear it and its cached enrollment, then bootstrap
    /// and retry once under the root lease.
    pub async fn enroll_child<T, E, FRoot, FChild>(
        &self,
        root_key: &SessionKey,
        enroll_root: impl FnOnce() -> FRoot,
        mut enroll_child: impl FnMut(Uuid) -> FChild,
        may_be_stale_parent: impl Fn(&E) -> bool,
    ) -> Result<T, E>
    where
        FRoot: std::future::Future<Output = Result<Uuid, E>>,
        FChild: std::future::Future<Output = Result<T, E>>,
    {
        let _lease = self.acquire_parent_lease(root_key).await;
        if let Some(identity) = self.parents.get(root_key) {
            match enroll_child(identity.0).await {
                Ok(enrolled) => return Ok(enrolled),
                Err(error) if !may_be_stale_parent(&error) => return Err(error),
                Err(_) => self.forget_parent(root_key, identity),
            }
        }
        let parent = enroll_root().await?;
        enroll_child(parent).await
    }

    pub(crate) fn put(&self, key: &SessionKey, session: Enrollment, parent: Option<(Uuid, i64)>) {
        let cache = || self.cache.put(key.clone(), session);
        if let Some(identity) = parent {
            self.parents.with_current(key, identity, |_| cache());
        } else {
            cache();
        }
    }

    pub(crate) fn forget_parent(&self, key: &SessionKey, identity: (Uuid, i64)) {
        self.parents.with_current(key, identity, |known| {
            known.remove(key);
            self.cache.discard(key);
        });
    }
}

impl Parents {
    pub(super) fn get(&self, key: &SessionKey) -> Option<(Uuid, i64)> {
        let mut known = self.0.lock().ok()?;
        let parent = known.get_mut(key)?;
        parent.touched = Instant::now();
        Some(parent.identity)
    }

    pub(super) fn remember(&self, key: &SessionKey, identity: (Uuid, i64)) {
        let Ok(mut known) = self.0.lock() else { return };
        if known
            .get(key)
            .is_some_and(|parent| parent.identity.1 > identity.1)
        {
            return;
        }
        if known.len() >= MAX_PARENTS && !known.contains_key(key) {
            evict_oldest(&mut known);
        }
        known.insert(
            key.clone(),
            Parent {
                identity,
                touched: Instant::now(),
            },
        );
    }

    fn with_current(
        &self,
        key: &SessionKey,
        identity: (Uuid, i64),
        apply: impl FnOnce(&mut BTreeMap<SessionKey, Parent>),
    ) {
        if let Ok(mut known) = self.0.lock()
            && known
                .get(key)
                .is_some_and(|parent| parent.identity == identity)
        {
            apply(&mut known);
        }
    }
}

fn evict_oldest(known: &mut BTreeMap<SessionKey, Parent>) {
    let oldest = known
        .iter()
        .min_by_key(|(_, parent)| parent.touched)
        .map(|(key, _)| key.clone());
    if let Some(oldest) = oldest {
        known.remove(&oldest);
    }
}
