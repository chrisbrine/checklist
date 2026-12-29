//! Bounded, zeroizing, single-flight caches for GitHub App tokens, JWTs and owner installations.

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{Ordering, compiler_fence};
use std::sync::{Arc, Mutex as StdMutex, Weak};
use std::time::{Duration as StdDuration, Instant};

use checklist_integration_core::SourceError;
use time::{Duration, OffsetDateTime};
use tokio::sync::Mutex as AsyncMutex;

use crate::auth::{AppCacheKey, ResolvedAuth, mint_app_jwt};

const TOKEN_RENEWAL_MARGIN_SECONDS: i64 = 120;
const JWT_CACHE_TTL_SECONDS: i64 = 420;
const INSTALLATION_CACHE_TTL: StdDuration = StdDuration::from_secs(10 * 60);
const MAX_TOKEN_ENTRIES: usize = 256;
const MAX_JWT_ENTRIES: usize = 256;
const MAX_INSTALLATION_ENTRIES: usize = 512;

type JwtCacheKey = (u64, [u8; 32]);
type OwnerInstallKey = (u64, [u8; 32], String);

pub(crate) struct CachedInstallationToken {
    pub(crate) token: String,
    pub(crate) expires_at: OffsetDateTime,
    pub(crate) minted_at_ctx: OffsetDateTime,
    pub(crate) minted_at_wall: Instant,
    pub(crate) use_wall_clock: bool,
    pub(crate) permissions: BTreeMap<String, String>,
    pub(crate) account_login: Option<String>,
}

impl Drop for CachedInstallationToken {
    fn drop(&mut self) {
        zeroize_string(&mut self.token);
    }
}

impl CachedInstallationToken {
    fn is_fresh(&self, observed_at: OffsetDateTime) -> bool {
        let effective_now = effective_clock(
            observed_at,
            self.minted_at_ctx,
            self.minted_at_wall,
            self.use_wall_clock,
        );
        self.expires_at > effective_now + Duration::seconds(TOKEN_RENEWAL_MARGIN_SECONDS)
    }
}

struct CachedJwt {
    token: String,
    expires_at: OffsetDateTime,
    minted_at_ctx: OffsetDateTime,
    minted_at_wall: Instant,
    use_wall_clock: bool,
}

impl Drop for CachedJwt {
    fn drop(&mut self) {
        zeroize_string(&mut self.token);
    }
}

impl CachedJwt {
    fn is_fresh(&self, observed_at: OffsetDateTime) -> bool {
        let effective_now = effective_clock(
            observed_at,
            self.minted_at_ctx,
            self.minted_at_wall,
            self.use_wall_clock,
        );
        self.expires_at > effective_now
    }
}

struct CachedInstallationId {
    installation_id: u64,
    expires_at: Instant,
}

/// Zeroizing string guard for ephemeral JWTs held during HTTP requests.
pub(crate) struct EphemeralSecret(String);

impl EphemeralSecret {
    pub(crate) fn new(secret: String) -> Self {
        Self(secret)
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl Drop for EphemeralSecret {
    fn drop(&mut self) {
        zeroize_string(&mut self.0);
    }
}

/// In-memory installation token, App JWT and unbound installation cache with single-flight locking.
#[derive(Default)]
pub(crate) struct TokenCache {
    entries: AsyncMutex<HashMap<AppCacheKey, CachedInstallationToken>>,
    inflight: StdMutex<HashMap<AppCacheKey, Weak<AsyncMutex<()>>>>,
    jwts: StdMutex<HashMap<JwtCacheKey, CachedJwt>>,
    installations: StdMutex<HashMap<OwnerInstallKey, CachedInstallationId>>,
}

impl TokenCache {
    /// Acquire a per-key single-flight lock so concurrent refreshes mint only once.
    pub(crate) fn single_flight_lock(&self, key: AppCacheKey) -> Arc<AsyncMutex<()>> {
        let Ok(mut guard) = self.inflight.lock() else {
            return Arc::new(AsyncMutex::new(()));
        };
        guard.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = guard.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        let lock = Arc::new(AsyncMutex::new(()));
        guard.insert(key, Arc::downgrade(&lock));
        lock
    }

    pub(crate) async fn get_fresh(
        &self,
        key: AppCacheKey,
        now: OffsetDateTime,
    ) -> Option<ResolvedAuth> {
        let mut guard = self.entries.lock().await;
        guard.retain(|_, entry| entry.is_fresh(now));
        let entry = guard.get(&key)?;
        Some(ResolvedAuth {
            bearer_token: entry.token.clone(),
            is_app_installation: true,
            app_cache_key: Some(key),
            account_display: entry
                .account_login
                .as_ref()
                .map(|login| format!("{login} (GitHub App)")),
            permissions: entry.permissions.clone(),
            expires_at: Some(entry.expires_at),
        })
    }

    pub(crate) async fn put(
        &self,
        key: AppCacheKey,
        entry: CachedInstallationToken,
        observed_at: OffsetDateTime,
    ) {
        let mut guard = self.entries.lock().await;
        guard.retain(|_, existing| existing.is_fresh(observed_at));
        evict_oldest_if_full(
            &mut guard,
            &key,
            MAX_TOKEN_ENTRIES,
            |e: &CachedInstallationToken| e.expires_at,
        );
        guard.insert(key, entry);
    }

    pub(crate) async fn evict(&self, key: AppCacheKey) {
        self.entries.lock().await.remove(&key);
    }

    pub(crate) async fn evict_on_auth_error<T>(
        &self,
        key: Option<AppCacheKey>,
        res: &Result<T, SourceError>,
    ) {
        if is_definitive_auth_error(res)
            && let Some(cache_key) = key
        {
            self.evict(cache_key).await;
        }
    }

    pub(crate) fn get_or_mint_jwt(
        &self,
        app_id: u64,
        key_fp: [u8; 32],
        private_key_pem: &str,
        observed_at: OffsetDateTime,
    ) -> Result<EphemeralSecret, SourceError> {
        let key = (app_id, key_fp);
        if let Some(secret) = self.lookup_cached_jwt(key, observed_at) {
            return Ok(secret);
        }
        let minted = mint_app_jwt(app_id, private_key_pem, observed_at)?;
        self.store_cached_jwt(key, minted.clone(), observed_at);
        Ok(EphemeralSecret::new(minted))
    }

    fn lookup_cached_jwt(
        &self,
        key: (u64, [u8; 32]),
        observed_at: OffsetDateTime,
    ) -> Option<EphemeralSecret> {
        let mut guard = self.jwts.lock().ok()?;
        guard.retain(|_, entry| entry.is_fresh(observed_at));
        guard
            .get(&key)
            .map(|cached| EphemeralSecret::new(cached.token.clone()))
    }

    fn store_cached_jwt(&self, key: (u64, [u8; 32]), token: String, observed_at: OffsetDateTime) {
        let expires_at = observed_at + Duration::seconds(JWT_CACHE_TTL_SECONDS);
        let use_wall_clock = expires_at > OffsetDateTime::now_utc();
        let Ok(mut guard) = self.jwts.lock() else {
            return;
        };
        evict_oldest_if_full(&mut guard, &key, MAX_JWT_ENTRIES, |e: &CachedJwt| {
            e.expires_at
        });
        guard.insert(
            key,
            CachedJwt {
                token,
                expires_at,
                minted_at_ctx: observed_at,
                minted_at_wall: Instant::now(),
                use_wall_clock,
            },
        );
    }

    pub(crate) fn get_installation_id(
        &self,
        app_id: u64,
        key_fp: [u8; 32],
        owner: &str,
    ) -> Option<u64> {
        let now = Instant::now();
        let key = (app_id, key_fp, owner.trim().to_ascii_lowercase());
        let mut guard = self.installations.lock().ok()?;
        let entry = guard.get(&key)?;
        if entry.expires_at > now {
            return Some(entry.installation_id);
        }
        guard.remove(&key);
        None
    }

    pub(crate) fn put_installation_id(
        &self,
        app_id: u64,
        key_fp: [u8; 32],
        owner: &str,
        installation_id: u64,
    ) {
        let Ok(mut guard) = self.installations.lock() else {
            return;
        };
        let now = Instant::now();
        guard.retain(|_, entry| entry.expires_at > now);
        let key = (app_id, key_fp, owner.trim().to_ascii_lowercase());
        evict_oldest_if_full(
            &mut guard,
            &key,
            MAX_INSTALLATION_ENTRIES,
            |e: &CachedInstallationId| e.expires_at,
        );
        guard.insert(
            key,
            CachedInstallationId {
                installation_id,
                expires_at: now + INSTALLATION_CACHE_TTL,
            },
        );
    }

    pub(crate) fn evict_installation_id(&self, app_id: u64, key_fp: [u8; 32], owner: &str) {
        if let Ok(mut guard) = self.installations.lock() {
            guard.remove(&(app_id, key_fp, owner.trim().to_ascii_lowercase()));
        }
    }
}

fn evict_oldest_if_full<K: Eq + std::hash::Hash + Clone, V, T: Ord>(
    map: &mut HashMap<K, V>,
    key: &K,
    cap: usize,
    expiry: impl Fn(&V) -> T,
) {
    if !map.contains_key(key)
        && map.len() >= cap
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, v)| expiry(v))
            .map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
}

pub(crate) fn is_definitive_auth_error<T>(res: &Result<T, SourceError>) -> bool {
    matches!(
        res,
        Err(SourceError::CredentialRejected { .. }
            | SourceError::CredentialExpired { .. }
            | SourceError::PermissionMissing { .. }
            | SourceError::InstallationMissing { .. }
            | SourceError::ApprovalPending { .. })
    )
}

fn effective_clock(
    observed_at: OffsetDateTime,
    minted_at_ctx: OffsetDateTime,
    minted_at_wall: Instant,
    use_wall_clock: bool,
) -> OffsetDateTime {
    if use_wall_clock {
        OffsetDateTime::now_utc().max(observed_at)
    } else {
        let elapsed = Duration::try_from(minted_at_wall.elapsed()).unwrap_or(Duration::ZERO);
        observed_at.max(minted_at_ctx + elapsed)
    }
}

pub(crate) fn zeroize_bytes(bytes: &mut [u8]) {
    for byte in bytes {
        // SAFETY: `byte` is a valid, aligned, exclusively borrowed mutable reference.
        unsafe { std::ptr::write_volatile(byte, 0) };
    }
    compiler_fence(Ordering::SeqCst);
}

pub(crate) fn zeroize_string(secret: &mut String) {
    // SAFETY: Overwriting every byte with 0 keeps the underlying buffer valid UTF-8.
    unsafe { zeroize_bytes(secret.as_bytes_mut()) };
    secret.clear();
}
