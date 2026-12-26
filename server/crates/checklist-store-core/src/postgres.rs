//! Connection and health functions shared with the process bootstrap.

use super::Error;
pub use sqlx::PgPool as Pool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use std::time::Duration;

/// Prepared statements cached per PostgreSQL connection across all store pools.
/// Sized above sqlx's 100-statement default so connections stop thrashing plans.
pub const STATEMENT_CACHE_CAPACITY: usize = 1024;

/// Dedicated bounded connection ceiling for external integration queries
/// (`docs/external-integrations.md` §2.2), mirroring the 4-connection delivery-hint pool.
pub const INTEGRATION_POOL_MAX_CONNECTIONS: u32 = 4;

pub fn configure_connect_options(options: PgConnectOptions) -> PgConnectOptions {
    options.statement_cache_capacity(STATEMENT_CACHE_CAPACITY)
}

/// Derive a dedicated lazy bounded 4-connection pool for integration queries from
/// the primary pool's connection options so integration work cannot starve the API pool.
pub fn integration_pool_from(primary: &Pool) -> Pool {
    let options = configure_connect_options((*primary.connect_options()).clone());
    PgPoolOptions::new()
        .max_connections(INTEGRATION_POOL_MAX_CONNECTIONS)
        .acquire_timeout(Duration::from_secs(2))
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
}
