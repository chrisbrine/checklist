//! Per-provider bounded concurrency semaphore and `Retry-After`/reset backoff scheduler (§8.2).

mod headers;

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use checklist_integration_core::IntegrationProviderRegistry;
use time::OffsetDateTime;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::EdgeError;

pub use headers::{
    ResponseRateHeaders, extract_backoff_until, parse_reset_timestamp, parse_retry_after,
};

pub const MAX_CONCURRENT_PER_PROVIDER: usize = 2;

static NEXT_SCHEDULER_ID: AtomicU64 = AtomicU64::new(1);

tokio::task_local! {
    static HELD_PERMITS: Vec<(u64, String)>;
}

/// Guard releasing a provider concurrency slot when dropped.
pub struct RateLimitPermit {
    _permit: Option<OwnedSemaphorePermit>,
}

/// Coordinates per-provider concurrency caps (`<= 2`) and per-(provider, scope) backoff windows.
pub struct RateLimitScheduler {
    id: u64,
    semaphores: Mutex<HashMap<String, Arc<Semaphore>>>,
    limits: HashMap<String, usize>,
    backoff: Mutex<HashMap<(String, String), OffsetDateTime>>,
}

impl Default for RateLimitScheduler {
    fn default() -> Self {
        Self {
            id: NEXT_SCHEDULER_ID.fetch_add(1, Ordering::Relaxed),
            semaphores: Mutex::new(HashMap::new()),
            limits: HashMap::new(),
            backoff: Mutex::new(HashMap::new()),
        }
    }
}

impl RateLimitScheduler {
    pub fn from_registry(registry: &IntegrationProviderRegistry) -> Self {
        let limits = registry
            .manifests()
            .into_iter()
            .map(|m| {
                let cap = (m.rate_limit_hints.max_concurrent_requests as usize)
                    .clamp(1, MAX_CONCURRENT_PER_PROVIDER);
                (m.id.clone(), cap)
            })
            .collect();
        Self {
            limits,
            ..Self::default()
        }
    }

    pub fn concurrency_limit(&self, provider_id: &str) -> usize {
        self.limits
            .get(provider_id)
            .copied()
            .unwrap_or(MAX_CONCURRENT_PER_PROVIDER)
            .clamp(1, MAX_CONCURRENT_PER_PROVIDER)
    }

    /// Run `fut` under one provider permit; nested `acquire` on this task reuses it.
    pub async fn with_permit<F: Future<Output = T>, T>(
        &self,
        provider_id: &str,
        scope_key: Option<&str>,
        fut: F,
    ) -> Result<T, EdgeError> {
        let _permit = self.acquire(provider_id, scope_key).await?;
        let mut held = HELD_PERMITS.try_with(Clone::clone).unwrap_or_default();
        let entry = (self.id, provider_id.to_owned());
        if !held.contains(&entry) {
            held.push(entry);
        }
        Ok(HELD_PERMITS.scope(held, fut).await)
    }

    /// Wait for any active backoff deadline and acquire a provider concurrency permit.
    pub async fn acquire(
        &self,
        pid: &str,
        scope: Option<&str>,
    ) -> Result<RateLimitPermit, EdgeError> {
        if task_holds_permit(self.id, pid) {
            self.wait_backoff(pid, scope).await;
            return Ok(RateLimitPermit { _permit: None });
        }
        let sem = self.provider_semaphore(pid)?;
        acquire_with_backoff(self, &sem, pid, scope).await
    }

    async fn wait_backoff(&self, pid: &str, scope: Option<&str>) {
        while let Some(delay) = self.next_backoff_sleep(pid, scope) {
            tokio::time::sleep(delay).await;
        }
    }

    fn next_backoff_sleep(&self, pid: &str, scope: Option<&str>) -> Option<StdDuration> {
        let now = OffsetDateTime::now_utc();
        let wait = self.blocked_until(pid, scope, now)? - now;
        if !wait.is_positive() {
            return None;
        }
        Some(StdDuration::from_nanos(
            u64::try_from(wait.whole_nanoseconds()).unwrap_or(0),
        ))
    }

    pub fn record_response_headers(
        &self,
        pid: &str,
        scope: Option<&str>,
        resp: &ResponseRateHeaders<'_>,
        now: OffsetDateTime,
    ) -> Option<OffsetDateTime> {
        let until = extract_backoff_until(resp, now)?;
        if until > now {
            self.record_backoff(pid, scope, until);
        }
        Some(until)
    }

    pub fn record_backoff(&self, pid: &str, scope: Option<&str>, retry_until: OffsetDateTime) {
        let Ok(mut guard) = self.backoff.lock() else {
            return;
        };
        let key = (pid.to_owned(), scope.unwrap_or_default().to_owned());
        guard
            .entry(key)
            .and_modify(|e| *e = (*e).max(retry_until))
            .or_insert(retry_until);
    }

    fn blocked_until(
        &self,
        pid: &str,
        scope: Option<&str>,
        now: OffsetDateTime,
    ) -> Option<OffsetDateTime> {
        let mut guard = self.backoff.lock().ok()?;
        guard.retain(|_, deadline| *deadline > now);
        let global = guard.get(&(pid.to_owned(), String::new())).copied();
        let scoped = scope
            .filter(|s| !s.is_empty())
            .and_then(|s| guard.get(&(pid.to_owned(), s.to_owned())).copied());
        global.into_iter().chain(scoped).max()
    }

    fn provider_semaphore(&self, pid: &str) -> Result<Arc<Semaphore>, EdgeError> {
        let mut guard = self
            .semaphores
            .lock()
            .map_err(|_| EdgeError::Internal("rate-limit semaphore lock poisoned"))?;
        let limit = self.concurrency_limit(pid);
        let sem = guard
            .entry(pid.to_owned())
            .or_insert_with(|| Arc::new(Semaphore::new(limit)));
        Ok(Arc::clone(sem))
    }
}

fn task_holds_permit(scheduler_id: u64, provider_id: &str) -> bool {
    HELD_PERMITS
        .try_with(|h| {
            h.iter()
                .any(|(id, p)| *id == scheduler_id && p == provider_id)
        })
        .unwrap_or(false)
}

async fn acquire_with_backoff(
    sched: &RateLimitScheduler,
    sem: &Arc<Semaphore>,
    pid: &str,
    scope: Option<&str>,
) -> Result<RateLimitPermit, EdgeError> {
    loop {
        sched.wait_backoff(pid, scope).await;
        let permit = Arc::clone(sem)
            .acquire_owned()
            .await
            .map_err(|_| EdgeError::Internal("rate-limit semaphore closed"))?;
        if sched.next_backoff_sleep(pid, scope).is_none() {
            return Ok(RateLimitPermit {
                _permit: Some(permit),
            });
        }
        drop(permit);
    }
}
