use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions},
};
use std::{
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

/// The service owns the outer Arc for its lifetime. Only the return hook needs
/// a weak reference back to the pool. Ordinary clients share SQLx's own handle.
pub(super) fn open(options: PgConnectOptions, limit: u32, idle: Duration) -> Arc<PgPool> {
    let last_needed = Mutex::new(vec![Instant::now(); limit as usize]);
    Arc::new_cyclic(|owner: &Weak<PgPool>| {
        let owner = owner.clone();
        PgPoolOptions::new()
            .max_connections(limit)
            .acquire_timeout(Duration::from_secs(5))
            .idle_timeout(idle)
            .after_release(move |_, _| {
                let keep = keep_returned(&owner, &last_needed, idle);
                Box::pin(std::future::ready(Ok(keep)))
            })
            .connect_lazy_with(checklist_store_core::postgres::configure_connect_options(
                options,
            ))
    })
}

fn keep_returned(owner: &Weak<PgPool>, last_needed: &Mutex<Vec<Instant>>, idle: Duration) -> bool {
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

#[cfg(test)]
mod tests;
