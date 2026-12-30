use crate::pg::{
    clone_migrated_database, drop_disposable_database, has_integration_db, try_integration_endpoint,
};
use checklist_store_core::{Identity, InitialMode};
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use uuid::Uuid;

/// Isolated, template-cloned PostgreSQL 19 database for external-integration tests.
pub struct IntegrationTempDb {
    pub pool: PgPool,
    pub identity: Identity,
    pub endpoint: PgConnectOptions,
    pub db_name: String,
}

impl IntegrationTempDb {
    /// Open a disposable database cloned from the process-wide migrated template,
    /// returning `None` cleanly when no disposable PG environment variable is set.
    pub async fn try_open(
        prefix: &str,
        max_connections: u32,
        with_partitions: bool,
    ) -> Option<Self> {
        if !has_integration_db(prefix) {
            return None;
        }
        let endpoint = try_integration_endpoint()?;
        let db_name = clone_migrated_database(&endpoint, prefix).await;
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .connect_with(endpoint.clone().database(&db_name))
            .await
            .expect("connect integration test database");
        let identity = Identity {
            server_id: Uuid::new_v4(),
            incarnation: Uuid::new_v4(),
        };
        checklist_store_core::initialize(&pool, identity, InitialMode::Writable)
            .await
            .expect("initialize integration test store");
        if with_partitions {
            ensure_event_partitions(&pool, identity).await;
        }
        Some(Self {
            pool,
            identity,
            endpoint,
            db_name,
        })
    }

    pub async fn teardown(self) {
        self.pool.close().await;
        drop_disposable_database(&self.endpoint, &self.db_name).await;
    }
}

async fn ensure_event_partitions(pool: &PgPool, identity: Identity) {
    let sql = "SELECT checklist.maintain_event_partition(
            (date_trunc('month', clock_timestamp() AT TIME ZONE 'UTC') + make_interval(months => m))::date,
            true, $1, $2, NULL, NULL
        ) FROM generate_series(0, 1) AS m";
    sqlx::query(sql)
        .bind(identity.server_id)
        .bind(identity.incarnation)
        .execute(pool)
        .await
        .expect("maintain event partitions");
}
