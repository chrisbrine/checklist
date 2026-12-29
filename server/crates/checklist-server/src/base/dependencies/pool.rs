use sqlx::{PgPool, postgres::PgConnectOptions};
use std::{sync::Arc, time::Duration};

/// The service owns the outer Arc for its lifetime. Only the return hook needs
/// a weak reference back to the pool. Ordinary clients share SQLx's own handle.
pub(super) fn open(options: PgConnectOptions, limit: u32, idle: Duration) -> Arc<PgPool> {
    checklist_store_core::postgres::open_evicting_pool(options, limit, Duration::from_secs(5), idle)
}

#[cfg(test)]
mod tests;
