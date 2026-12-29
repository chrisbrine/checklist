//! Per-provider bounded concurrency semaphore and `Retry-After`/reset backoff scheduler (§8.2).
mod headers;

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration as StdDuration, Instant};

use checklist_integration_core::{IntegrationProviderRegistry, SourceError};
use time::OffsetDateTime;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::error::EdgeError;
pub use headers::{
    ResponseRateHeaders, extract_backoff_until, parse_reset_timestamp, parse_retry_after,
};

pub const MAX_CONCURRENT_PER_PROVIDER: usize = 2;
const MAX_INLINE_BACKOFF: StdDuration = StdDuration::from_secs(2);
const MAX_BACKOFF_ENTRIES: usize = 1024;
static NEXT_SCHEDULER_ID: AtomicU64 = AtomicU64::new(1);

tokio::task_local! {
    static HELD_PERMITS: Vec<(u64, String)>;
    static ACTIVE_LIMITER: Arc<RateLimitScheduler>;
}
pub(crate) async fn scope_active_limiter<F: Future>(
    lim: &Arc<RateLimitScheduler>,
    fut: F,
) -> F::Output {
    ACTIVE_LIMITER.scope(Arc::clone(lim), fut).await
}
pub(crate) fn active_limiter() -> Option<Arc<RateLimitScheduler>> {
    ACTIVE_LIMITER.try_with(Arc::clone).ok()
}
pub struct RateLimitPermit {
    _permit: Option<OwnedSemaphorePermit>,
}
pub struct RateLimitScheduler {
    id: u64,
    semaphores: Mutex<HashMap<String, Arc<Semaphore>>>,
    limits: HashMap<String, usize>,
    backoff: Mutex<HashMap<(String, String), OffsetDateTime>>,
    max_inline_backoff: StdDuration,
}
impl Default for RateLimitScheduler {
    fn default() -> Self {
        Self {
            id: NEXT_SCHEDULER_ID.fetch_add(1, Ordering::Relaxed),
            semaphores: Mutex::new(HashMap::new()),
            limits: HashMap::new(),
            backoff: Mutex::new(HashMap::new()),
            max_inline_backoff: MAX_INLINE_BACKOFF,
        }
    }
}
impl RateLimitScheduler {
    pub fn from_registry(reg: &IntegrationProviderRegistry) -> Self {
        let cap = |n: u32| (n as usize).clamp(1, MAX_CONCURRENT_PER_PROVIDER);
        let limits = reg
            .manifests()
            .into_iter()
            .map(|m| {
                (
                    m.id.clone(),
                    cap(m.rate_limit_hints.max_concurrent_requests),
                )
            })
            .collect();
        Self {
            limits,
            ..Self::default()
        }
    }
    pub fn concurrency_limit(&self, pid: &str) -> usize {
        self.limits
            .get(pid)
            .copied()
            .unwrap_or(MAX_CONCURRENT_PER_PROVIDER)
            .clamp(1, MAX_CONCURRENT_PER_PROVIDER)
    }
    pub async fn with_permit<F: Future<Output = T>, T>(
        &self,
        pid: &str,
        scope: Option<&str>,
        fut: F,
    ) -> Result<T, EdgeError> {
        let _permit = self.acquire(pid, scope).await?;
        let mut held = HELD_PERMITS.try_with(Clone::clone).unwrap_or_default();
        let entry = (self.id, pid.to_owned());
        if !held.contains(&entry) {
            held.push(entry);
        }
        Ok(HELD_PERMITS.scope(held, fut).await)
    }
    pub async fn acquire(
        &self,
        pid: &str,
        scope: Option<&str>,
    ) -> Result<RateLimitPermit, EdgeError> {
        if task_holds_permit(self.id, pid) {
            return self.reentrant_permit(pid, scope);
        }
        let sem = self.provider_semaphore(pid)?;
        acquire_with_backoff(self, &sem, pid, scope).await
    }
    fn reentrant_permit(
        &self,
        pid: &str,
        scope: Option<&str>,
    ) -> Result<RateLimitPermit, EdgeError> {
        match self.next_backoff_wait(pid, scope) {
            Some((_, until)) => Err(rate_limited_err(until)),
            None => Ok(RateLimitPermit { _permit: None }),
        }
    }
    async fn wait_bounded_backoff(
        &self,
        pid: &str,
        scope: Option<&str>,
        budget: Instant,
    ) -> Result<(), EdgeError> {
        while let Some((delay, until)) = self.next_backoff_wait(pid, scope) {
            self.check_backoff_budget(delay, until, budget)?;
            tokio::time::sleep(delay).await;
        }
        Ok(())
    }
    fn check_backoff_budget(
        &self,
        delay: StdDuration,
        until: OffsetDateTime,
        budget: Instant,
    ) -> Result<(), EdgeError> {
        if delay > self.max_inline_backoff || Instant::now() + delay > budget {
            return Err(rate_limited_err(until));
        }
        Ok(())
    }
    fn next_backoff_wait(
        &self,
        pid: &str,
        scope: Option<&str>,
    ) -> Option<(StdDuration, OffsetDateTime)> {
        let now = OffsetDateTime::now_utc();
        let until = self.blocked_until(pid, scope, now)?;
        let wait = until - now;
        let nanos = u64::try_from(wait.whole_nanoseconds()).unwrap_or(0);
        wait.is_positive()
            .then_some((StdDuration::from_nanos(nanos), until))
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
        let now = OffsetDateTime::now_utc();
        guard.retain(|_, d| *d > now);
        if retry_until <= now {
            return;
        }
        let key = (pid.to_owned(), scope.unwrap_or_default().to_owned());
        if !guard.contains_key(&key)
            && guard.len() >= MAX_BACKOFF_ENTRIES
            && let Some(oldest) = guard
                .iter()
                .min_by_key(|(_, d)| **d)
                .map(|(k, _)| k.clone())
        {
            guard.remove(&oldest);
        }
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
        guard.retain(|_, d| *d > now);
        let global = guard.get(&(pid.to_owned(), String::new())).copied();
        let scoped = scope
            .filter(|s| !s.is_empty())
            .and_then(|s| guard.get(&(pid.to_owned(), s.to_owned())).copied());
        global.into_iter().chain(scoped).max()
    }
    fn provider_semaphore(&self, pid: &str) -> Result<Arc<Semaphore>, EdgeError> {
        let mut g = self
            .semaphores
            .lock()
            .map_err(|_| EdgeError::Internal("rate-limit semaphore lock poisoned"))?;
        let lim = self.concurrency_limit(pid);
        Ok(Arc::clone(
            g.entry(pid.to_owned())
                .or_insert_with(|| Arc::new(Semaphore::new(lim))),
        ))
    }
}
fn rate_limited_err(until: OffsetDateTime) -> EdgeError {
    EdgeError::Source(SourceError::RateLimited {
        retry_after_at: Some(until),
        message: "external provider rate limited request".into(),
    })
}
fn task_holds_permit(sid: u64, pid: &str) -> bool {
    HELD_PERMITS
        .try_with(|h| h.iter().any(|(id, p)| *id == sid && p == pid))
        .unwrap_or(false)
}
async fn acquire_with_backoff(
    sched: &RateLimitScheduler,
    sem: &Arc<Semaphore>,
    pid: &str,
    scope: Option<&str>,
) -> Result<RateLimitPermit, EdgeError> {
    let budget = Instant::now() + sched.max_inline_backoff;
    loop {
        sched.wait_bounded_backoff(pid, scope, budget).await?;
        let permit = Arc::clone(sem)
            .acquire_owned()
            .await
            .map_err(|_| EdgeError::Internal("rate-limit semaphore closed"))?;
        let Some((delay, until)) = sched.next_backoff_wait(pid, scope) else {
            return Ok(RateLimitPermit {
                _permit: Some(permit),
            });
        };
        drop(permit);
        if delay > sched.max_inline_backoff || Instant::now() + delay > budget {
            return Err(rate_limited_err(until));
        }
    }
}
