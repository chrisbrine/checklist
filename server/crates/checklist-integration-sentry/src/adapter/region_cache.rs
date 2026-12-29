//! Bounded TTL cache mapping `(credential_fingerprint, org_slug)` -> validated regional Sentry host.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use checklist_integration_core::SourceError;
use ring::digest::{SHA256, digest};

const REGION_CACHE_TTL: Duration = Duration::from_secs(10 * 60);
const REGION_CACHE_MAX_ENTRIES: usize = 512;

type CacheKey = ([u8; 32], String);

struct CachedHost {
    host: String,
    expires_at: Instant,
}

#[derive(Default)]
pub(crate) struct RegionHostCache {
    entries: Mutex<HashMap<CacheKey, CachedHost>>,
}

impl RegionHostCache {
    pub(crate) fn get(&self, secret: &str, org_slug: &str) -> Option<String> {
        let now = Instant::now();
        let key = cache_key(secret, org_slug);
        let mut guard = self.entries.lock().ok()?;
        let entry = guard.get(&key)?;
        if entry.expires_at > now {
            return Some(entry.host.clone());
        }
        guard.remove(&key);
        None
    }

    pub(crate) fn insert(&self, secret: &str, org_slug: &str, host: String) {
        let Ok(mut guard) = self.entries.lock() else {
            return;
        };
        let now = Instant::now();
        guard.retain(|_, v| v.expires_at > now);
        let key = cache_key(secret, org_slug);
        if !guard.contains_key(&key)
            && guard.len() >= REGION_CACHE_MAX_ENTRIES
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, v)| v.expires_at)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
        guard.insert(
            key,
            CachedHost {
                host,
                expires_at: now + REGION_CACHE_TTL,
            },
        );
    }

    pub(crate) fn evict(&self, secret: &str, org_slug: &str) {
        if let Ok(mut guard) = self.entries.lock() {
            guard.remove(&cache_key(secret, org_slug));
        }
    }

    pub(crate) fn evict_on_error<T>(
        &self,
        secret: &str,
        org_slug: &str,
        res: &Result<T, SourceError>,
    ) {
        if matches!(
            res,
            Err(SourceError::CredentialRejected { .. }
                | SourceError::CredentialExpired { .. }
                | SourceError::PermissionMissing { .. }
                | SourceError::ScopeNotFound { .. })
        ) {
            self.evict(secret, org_slug);
        }
    }
}

fn cache_key(secret: &str, org_slug: &str) -> CacheKey {
    let mut fp = [0u8; 32];
    fp.copy_from_slice(digest(&SHA256, secret.as_bytes()).as_ref());
    (fp, org_slug.trim().to_ascii_lowercase())
}
