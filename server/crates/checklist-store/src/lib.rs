//! PostgreSQL access for Checklist.

pub mod postgres {
    pub use sqlx::PgPool as Pool;
    use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
    use std::time::Duration;

    pub fn connect_lazy(database_url: &str) -> Result<Pool, &'static str> {
        if !database_url.starts_with("postgres://") && !database_url.starts_with("postgresql://") {
            return Err("invalid CHECKLIST_DATABASE_URL");
        }
        let options = database_url
            .parse::<PgConnectOptions>()
            .map_err(|_| "invalid CHECKLIST_DATABASE_URL")?;
        Ok(PgPoolOptions::new()
            .max_connections(4)
            .acquire_timeout(Duration::from_secs(2))
            .connect_lazy_with(options))
    }

    pub async fn check(pool: &Pool) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT 1").execute(pool).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn rejects_non_postgres_urls() {
        assert!(super::postgres::connect_lazy("https://example.test").is_err());
    }
}
