//! Connection and health functions shared with the process bootstrap.

use super::Error;
pub use sqlx::PgPool as Pool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::{
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

/// Prepared statements cached per PostgreSQL connection across all store pools.
/// Sized above sqlx's 100-statement default so connections stop thrashing plans.
pub const STATEMENT_CACHE_CAPACITY: usize = 1024;

/// Dedicated bounded connection ceiling for external integration queries
/// (`docs/external-integrations.md` §2.2), mirroring the 4-connection delivery-hint pool.
pub const INTEGRATION_POOL_MAX_CONNECTIONS: u32 = 4;

/// Default idle timeout applied to API, background, hint, and integration pools.
pub const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

pub fn configure_connect_options(options: PgConnectOptions) -> PgConnectOptions {
    options.statement_cache_capacity(STATEMENT_CACHE_CAPACITY)
}

/// Open a lazy PostgreSQL pool with both SQLx's `idle_timeout` and an `after_release`
/// concurrency high-water eviction hook that sheds burst connections even under steady
/// serial probes. The caller keeps the returned `Arc<Pool>` alive for the pool's lifetime.
pub fn open_evicting_pool(
    options: PgConnectOptions,
    limit: u32,
    acquire_timeout: Duration,
    idle: Duration,
) -> Arc<Pool> {
    let last_needed = Mutex::new(vec![Instant::now(); limit as usize]);
    Arc::new_cyclic(|owner: &Weak<Pool>| {
        let owner = owner.clone();
        PgPoolOptions::new()
            .max_connections(limit)
            .acquire_timeout(acquire_timeout)
            .idle_timeout(idle)
            .after_release(move |_, _| {
                let keep = keep_returned(&owner, &last_needed, idle);
                Box::pin(std::future::ready(Ok(keep)))
            })
            .connect_lazy_with(configure_connect_options(options))
    })
}

fn keep_returned(owner: &Weak<Pool>, last_needed: &Mutex<Vec<Instant>>, idle: Duration) -> bool {
    let (Some(pool), Ok(mut times)) = (owner.upgrade(), last_needed.lock()) else {
        return true;
    };
    let size = pool.size() as usize;
    retain(&mut times[..size], pool.num_idle(), Instant::now(), idle)
}

// SQLx cycles through the idle queue in FIFO order. Even serial heartbeats
// can keep every connection from a burst below the individual idle timeout.
// Remember when each level of concurrency was last needed, plus one spare.
// Decline only the connection being returned. No timer or extra checkout.
fn retain(times: &mut [Instant], available: usize, now: Instant, idle: Duration) -> bool {
    let busy = times.len().saturating_sub(available);
    let needed = (busy + 1).min(times.len());
    times[..needed].fill(now);
    // SQLx decrements size only after the asynchronous close. A concurrent
    // return can still see the same size, so retire each level only once.
    if let Some(last) = times.last_mut()
        && now.duration_since(*last) >= idle
    {
        *last = now;
        return false;
    }
    true
}

/// Derive a dedicated lazy bounded 4-connection pool with idle-eviction hooks for
/// integration queries from the primary pool's connection options.
pub fn integration_pool_arc_from(primary: &Pool) -> Arc<Pool> {
    let options = (*primary.connect_options()).clone();
    open_evicting_pool(
        options,
        INTEGRATION_POOL_MAX_CONNECTIONS,
        Duration::from_secs(2),
        DEFAULT_IDLE_TIMEOUT,
    )
}

/// Derive a dedicated lazy bounded 4-connection pool for integration queries from
/// the primary pool's connection options so integration work cannot starve the API pool.
pub fn integration_pool_from(primary: &Pool) -> Pool {
    let options = configure_connect_options((*primary.connect_options()).clone());
    PgPoolOptions::new()
        .max_connections(INTEGRATION_POOL_MAX_CONNECTIONS)
        .acquire_timeout(Duration::from_secs(2))
        .idle_timeout(DEFAULT_IDLE_TIMEOUT)
        .connect_lazy_with(options)
}

pub fn connect_lazy(database_url: &str) -> Result<Pool, &'static str> {
    if !database_url.starts_with("postgres://") && !database_url.starts_with("postgresql://") {
        return Err("invalid CHECKLIST_DATABASE_URL");
    }
    let options = configure_connect_options(
        database_url
            .parse::<PgConnectOptions>()
            .map_err(|_| "invalid CHECKLIST_DATABASE_URL")?,
    );
    Ok(PgPoolOptions::new()
        .max_connections(12)
        .acquire_timeout(Duration::from_secs(5))
        .connect_lazy_with(options))
}

pub async fn check(pool: &Pool) -> Result<(), Error> {
    sqlx::query!("SELECT 1 AS alive").fetch_one(pool).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_non_postgres_urls() {
        assert!(connect_lazy("https://example.test").is_err());
    }

    #[tokio::test]
    async fn sets_statement_cache_capacity_to_1024() {
        assert_eq!(STATEMENT_CACHE_CAPACITY, 1024);
        let options = configure_connect_options(
            "postgres://postgres@127.0.0.1:5432/checklist"
                .parse()
                .unwrap(),
        );
        assert!(format!("{options:?}").contains("statement_cache_capacity: 1024"));
        let pool = connect_lazy("postgres://postgres@127.0.0.1:5432/checklist").unwrap();
        let debug = format!("{:?}", pool.connect_options());
        assert!(
            debug.contains("statement_cache_capacity: 1024"),
            "unexpected connect options: {debug}"
        );
    }

    #[test]
    fn retain_evicts_surplus_slots_once_and_keeps_one_spare() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let idle = Duration::from_secs(60);
        let mut times = [start; 6];
        let now = start + idle;
        assert!(!retain(&mut times, 4, now, idle));
        assert!(retain(&mut times, 4, now, idle));
        assert!(!retain(&mut times[..5], 4, now, idle));

        let mut burst = [start; 8];
        assert!(retain(&mut burst, 7, at(49), idle));
        assert!(retain(&mut burst, 4, at(50), idle));
        assert!(!retain(&mut burst, 7, at(60), idle));
        assert!(retain(&mut burst[..5], 4, at(109), idle));
        assert!(!retain(&mut burst[..5], 4, at(110), idle));
        assert!(retain(&mut burst[..2], 1, at(180), idle));
    }

    #[tokio::test]
    async fn integration_pool_helpers_apply_idle_timeout_and_bounds() {
        let base = connect_lazy("postgres://postgres@127.0.0.1:1/unused").unwrap();
        let arc_pool = integration_pool_arc_from(&base);
        assert_eq!(
            arc_pool.options().get_max_connections(),
            INTEGRATION_POOL_MAX_CONNECTIONS
        );
        assert_eq!(
            arc_pool.options().get_acquire_timeout(),
            Duration::from_secs(2)
        );
        assert_eq!(
            arc_pool.options().get_idle_timeout(),
            Some(DEFAULT_IDLE_TIMEOUT)
        );

        let direct = integration_pool_from(&base);
        assert_eq!(
            direct.options().get_idle_timeout(),
            Some(DEFAULT_IDLE_TIMEOUT)
        );
    }
}
