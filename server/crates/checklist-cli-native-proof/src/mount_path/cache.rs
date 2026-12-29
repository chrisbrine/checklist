//! Short-TTL caches for container bind mounts and `docker inspect` live snapshots.

#[cfg(target_os = "linux")]
use super::Mount;
use std::sync::Mutex;
#[cfg(target_os = "linux")]
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, PoisonError},
    time::{Duration, Instant},
};

#[cfg(target_os = "linux")]
const MAX_CACHED_CONTAINERS: usize = 64;
#[cfg(target_os = "linux")]
const MAX_UNKNOWN_IDS: usize = 64;

/// Lazily populate and clone a shared value behind a `Mutex<Option<T>>`.
pub fn cached_slot<T: Clone>(
    slot: &Mutex<Option<T>>,
    init: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let mut guard = slot
        .lock()
        .map_err(|_| std::io::Error::other("cache lock unavailable"))?;
    match guard.as_ref() {
        Some(value) => Ok(value.clone()),
        None => Ok(guard.insert(init()?).clone()),
    }
}

#[cfg(target_os = "linux")]
struct CachedMounts {
    mount_namespace: String,
    mounts: Arc<Vec<Mount>>,
    fetched_at: Instant,
}

/// Short-TTL cache of per-container bind mounts keyed by `(name, mount_namespace)`.
#[cfg(target_os = "linux")]
pub struct MountsCache(Mutex<BTreeMap<String, CachedMounts>>);

#[cfg(target_os = "linux")]
impl Default for MountsCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(target_os = "linux")]
impl MountsCache {
    pub const fn new() -> Self {
        Self(Mutex::new(BTreeMap::new()))
    }

    pub fn resolve<T, E>(
        &self,
        ttl: Duration,
        name: &str,
        mount_namespace: &str,
        fetch: impl FnOnce() -> Result<Vec<Mount>, E>,
        locate: impl Fn(&[Mount]) -> Result<T, E>,
    ) -> Result<T, E> {
        let cached = {
            let guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
            guard
                .get(name)
                .filter(|e| e.mount_namespace == mount_namespace && e.fetched_at.elapsed() < ttl)
                .map(|e| Arc::clone(&e.mounts))
        };
        if let Some(mounts) = cached
            && let Ok(found) = locate(&mounts)
        {
            return Ok(found);
        }
        let mounts = Arc::new(fetch()?);
        let found = locate(&mounts)?;
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= MAX_CACHED_CONTAINERS && !guard.contains_key(name) {
            guard.clear();
        }
        guard.insert(
            name.to_owned(),
            CachedMounts {
                mount_namespace: mount_namespace.to_owned(),
                mounts,
                fetched_at: Instant::now(),
            },
        );
        Ok(found)
    }
}

#[cfg(target_os = "linux")]
struct Snapshot<T> {
    fetched_at: Instant,
    names: Vec<String>,
    entries: Vec<(String, T)>,
    unknown_ids: BTreeSet<String>,
}

/// Short-TTL cache of container inspect snapshots with live validation and stampede guard.
#[cfg(target_os = "linux")]
pub struct SnapshotCache<T>(Mutex<Option<Snapshot<T>>>);

#[cfg(target_os = "linux")]
impl<T> Default for SnapshotCache<T> {
    fn default() -> Self {
        Self(Mutex::new(None))
    }
}

#[cfg(target_os = "linux")]
impl<T: Clone> SnapshotCache<T> {
    pub fn get_or_refresh<E>(
        &self,
        ttl: Duration,
        names: &[&str],
        peer_id: Option<&str>,
        still_valid: impl Fn(&T) -> bool,
        refresh: impl FnOnce() -> Result<Vec<(String, T)>, E>,
    ) -> Result<Vec<T>, E> {
        let cached = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(snap) = cached.as_ref()
            && snapshot_usable(snap, ttl, names, peer_id, &still_valid)
        {
            return Ok(snap.entries.iter().map(|(_, v)| v.clone()).collect());
        }
        drop(cached);
        let entries = refresh()?;
        let values: Vec<T> = entries.iter().map(|(_, v)| v.clone()).collect();
        let names_owned: Vec<String> = names.iter().map(|&n| n.to_owned()).collect();
        let mut guard = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let unknown_ids = next_unknown_ids(guard.as_ref(), ttl, &names_owned, &entries, peer_id);
        *guard = Some(Snapshot {
            fetched_at: Instant::now(),
            names: names_owned,
            entries,
            unknown_ids,
        });
        Ok(values)
    }
}

#[cfg(target_os = "linux")]
fn next_unknown_ids<T>(
    prev: Option<&Snapshot<T>>,
    ttl: Duration,
    names: &[String],
    entries: &[(String, T)],
    peer_id: Option<&str>,
) -> BTreeSet<String> {
    let mut unknown_ids = prev
        .filter(|s| {
            s.fetched_at.elapsed() < ttl
                && s.names == names
                && s.entries.len() == entries.len()
                && s.entries.iter().zip(entries).all(|((a, _), (b, _))| a == b)
        })
        .map(|s| s.unknown_ids.clone())
        .unwrap_or_default();
    if let Some(id) = peer_id.filter(|id| !entries.iter().any(|(k, _)| k == id))
        && unknown_ids.len() < MAX_UNKNOWN_IDS
    {
        unknown_ids.insert(id.to_owned());
    }
    unknown_ids
}

#[cfg(target_os = "linux")]
fn snapshot_usable<T>(
    snap: &Snapshot<T>,
    ttl: Duration,
    names: &[&str],
    peer_id: Option<&str>,
    still_valid: &impl Fn(&T) -> bool,
) -> bool {
    if snap.fetched_at.elapsed() >= ttl
        || snap.names.len() != names.len()
        || !snap.names.iter().zip(names).all(|(a, b)| a == b)
    {
        return false;
    }
    if let Some(id) = peer_id
        && !snap.entries.iter().any(|(k, _)| k == id)
        && !snap.unknown_ids.contains(id)
    {
        return false;
    }
    snap.entries.iter().all(|(_, v)| still_valid(v))
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::mount_path::choose;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn mount(source: &str, destination: &str) -> Mount {
        Mount {
            kind: "bind".into(),
            source: source.into(),
            destination: destination.into(),
        }
    }

    fn resolve_game(cache: &MountsCache, ttl: Duration, ns: &str, calls: &AtomicUsize) -> String {
        cache
            .resolve(
                ttl,
                "c1",
                ns,
                || {
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, ()>(vec![mount("/srv/ai/workspaces", "/workspaces")])
                },
                |m| {
                    choose(m, "/workspaces/game")
                        .map(|(s, r)| format!("{s}/{r}"))
                        .ok_or(())
                },
            )
            .unwrap()
    }

    #[test]
    fn mounts_cache_reuses_and_invalidates_on_ns_ttl_or_mismatch() {
        let (cache, calls, ttl) = (
            MountsCache::new(),
            AtomicUsize::new(0),
            Duration::from_secs(10),
        );
        assert_eq!(
            resolve_game(&cache, ttl, "mnt:[1]", &calls),
            "/srv/ai/workspaces/game"
        );
        assert_eq!(
            resolve_game(&cache, ttl, "mnt:[1]", &calls),
            "/srv/ai/workspaces/game"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(
            resolve_game(&cache, ttl, "mnt:[2]", &calls),
            "/srv/ai/workspaces/game"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        cache.0.lock().unwrap().insert(
            "c1".into(),
            CachedMounts {
                mount_namespace: "mnt:[2]".into(),
                mounts: Arc::new(vec![mount("/srv/other", "/other")]),
                fetched_at: Instant::now(),
            },
        );
        assert_eq!(
            resolve_game(&cache, ttl, "mnt:[2]", &calls),
            "/srv/ai/workspaces/game"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            resolve_game(&cache, Duration::ZERO, "mnt:[2]", &calls),
            "/srv/ai/workspaces/game"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 4);
    }

    fn query_snap(
        cache: &SnapshotCache<String>,
        ttl: Duration,
        peer: &str,
        valid: bool,
        calls: &AtomicUsize,
    ) -> usize {
        let fetch = || {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, ()>(vec![("a".repeat(64), "c1".to_owned())])
        };
        let found = cache
            .get_or_refresh(ttl, &["c1"], Some(peer), |_| valid, fetch)
            .unwrap();
        assert_eq!(found, ["c1"]);
        calls.load(Ordering::SeqCst)
    }

    #[test]
    fn snapshot_cache_reuses_guards_unknown_peers_and_invalidates() {
        let (cache, calls, ttl) = (
            SnapshotCache::default(),
            AtomicUsize::new(0),
            Duration::from_secs(10),
        );
        let (id_a, id_b, id_c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        assert_eq!(query_snap(&cache, ttl, &id_a, true, &calls), 1);
        assert_eq!(query_snap(&cache, ttl, &id_a, true, &calls), 1);
        assert_eq!(query_snap(&cache, ttl, &id_b, true, &calls), 2);
        assert_eq!(query_snap(&cache, ttl, &id_b, true, &calls), 2);
        assert_eq!(query_snap(&cache, ttl, &id_c, true, &calls), 3);
        assert_eq!(query_snap(&cache, ttl, &id_b, true, &calls), 3);
        assert_eq!(query_snap(&cache, ttl, &id_c, true, &calls), 3);
        assert_eq!(query_snap(&cache, ttl, &id_a, false, &calls), 4);
        assert_eq!(query_snap(&cache, Duration::ZERO, &id_a, true, &calls), 5);
    }
}
