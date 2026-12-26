//! Per-provider bounded concurrency semaphore and `Retry-After`/reset backoff scheduler (§8.2).

mod headers;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use checklist_integration_core::IntegrationProviderRegistry;
use time::OffsetDateTime;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::EdgeError;

pub use headers::{
    ResponseRateHeaders, extract_backoff_until, parse_reset_timestamp, parse_retry_after,
};

/// Hard maximum concurrent outbound requests per provider (§8.2).
pub const MAX_CONCURRENT_PER_PROVIDER: usize = 2;

/// Guard releasing a provider concurrency slot when dropped.
pub struct RateLimitPermit {
    _permit: OwnedSemaphorePermit,
}

/// Coordinates per-provider concurrency caps (`<= 2`) and per-(provider, scope) backoff windows.
#[derive(Default)]
pub struct RateLimitScheduler {
    semaphores: Mutex<HashMap<String, Arc<Semaphore>>>,
    limits: HashMap<String, usize>,
    backoff: Mutex<HashMap<(String, String), OffsetDateTime>>,
}

impl RateLimitScheduler {
    /// Build a scheduler seeded with each registered provider's `rate_limit_hints` ceiling (`1..=2`).
    pub fn from_registry(registry: &IntegrationProviderRegistry) -> Self {
        let mut limits = HashMap::new();
        for manifest in registry.manifests() {
            let capped = (manifest.rate_limit_hints.max_concurrent_requests as usize)
                .clamp(1, MAX_CONCURRENT_PER_PROVIDER);
            limits.insert(manifest.id.clone(), capped);
        }
        Self {
            limits,
            ..Self::default()
        }
    }

    /// Configured concurrency limit for `provider_id` (`1..=2`).
    pub fn concurrency_limit(&self, provider_id: &str) -> usize {
        self.limits
            .get(provider_id)
            .copied()
            .unwrap_or(MAX_CONCURRENT_PER_PROVIDER)
            .clamp(1, MAX_CONCURRENT_PER_PROVIDER)
    }

    /// Wait cleanly for any active backoff deadline, then acquire a provider concurrency permit.
    pub async fn acquire(
        &self,
        provider_id: &str,
        scope_key: Option<&str>,
    ) -> Result<RateLimitPermit, EdgeError> {
        while let Some(delay) = self.next_backoff_sleep(provider_id, scope_key) {
            tokio::time::sleep(delay).await;
        }
        let sem = self.provider_semaphore(provider_id)?;
        let permit = sem
            .acquire_owned()
            .await
            .map_err(|_| EdgeError::Internal("rate-limit semaphore closed"))?;
        Ok(RateLimitPermit { _permit: permit })
    }

    fn next_backoff_sleep(
        &self,
        provider_id: &str,
        scope_key: Option<&str>,
    ) -> Option<StdDuration> {
        let now = OffsetDateTime::now_utc();
        let wait = self.blocked_until(provider_id, scope_key, now)? - now;
        if !wait.is_positive() {
            return None;
        }
        let nanos = u64::try_from(wait.whole_nanoseconds()).unwrap_or(0);
        Some(StdDuration::from_nanos(nanos))
    }

    /// Parse `Retry-After` and provider reset headers from an upstream response and store any
    /// resulting backoff deadline.
    pub fn record_response_headers(
        &self,
        provider_id: &str,
        scope_key: Option<&str>,
        response: &ResponseRateHeaders<'_>,
        now: OffsetDateTime,
    ) -> Option<OffsetDateTime> {
        let until = extract_backoff_until(response, now)?;
        if until > now {
            self.record_backoff(provider_id, scope_key, until);
        }
        Some(until)
    }

    /// Record an explicit backoff deadline (for example from `SourceError::RateLimited`).
    pub fn record_backoff(
        &self,
        provider_id: &str,
        scope_key: Option<&str>,
        retry_until: OffsetDateTime,
    ) {
        let Ok(mut guard) = self.backoff.lock() else {
            return;
        };
        let key = (
            provider_id.to_owned(),
            scope_key.unwrap_or_default().to_owned(),
        );
        match guard.get(&key).copied() {
            Some(existing) if existing >= retry_until => {}
            _ => {
                guard.insert(key, retry_until);
            }
        }
    }

    fn blocked_until(
        &self,
        provider_id: &str,
        scope_key: Option<&str>,
        now: OffsetDateTime,
    ) -> Option<OffsetDateTime> {
        let mut guard = self.backoff.lock().ok()?;
        guard.retain(|_, deadline| *deadline > now);
        let provider_global = guard.get(&(provider_id.to_owned(), String::new())).copied();
        let scoped = scope_key
            .filter(|s| !s.is_empty())
            .and_then(|s| guard.get(&(provider_id.to_owned(), s.to_owned())).copied());
        match (provider_global, scoped) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        }
    }

    fn provider_semaphore(&self, provider_id: &str) -> Result<Arc<Semaphore>, EdgeError> {
        let mut guard = self
            .semaphores
            .lock()
            .map_err(|_| EdgeError::Internal("rate-limit semaphore lock poisoned"))?;
        if let Some(existing) = guard.get(provider_id) {
            return Ok(Arc::clone(existing));
        }
        let limit = self.concurrency_limit(provider_id);
        let sem = Arc::new(Semaphore::new(limit));
        guard.insert(provider_id.to_owned(), Arc::clone(&sem));
        Ok(sem)
    }
}
