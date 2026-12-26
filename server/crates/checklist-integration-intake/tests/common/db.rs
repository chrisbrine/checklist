//! Shared disposable PG 19 and store seeding helpers for integration tests.

use std::sync::Arc;

use checklist_integration_core::{
    CredentialKind, ExternalVisibility, LinkFilterConfig, SetupMethodKind, StartMode,
};
use checklist_store_core::{Identity, InitialMode, Primary};
use checklist_store_integrations::{
    ConnectionState, CreateConnectionInput, CreateLinkInput, CredentialStorage, EpicMode,
    IntegrationStore,
};
use serde_json::json;
use sqlx::{AssertSqlSafe, Connection, PgConnection, PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

pub(crate) struct TempDb {
    pub(crate) primary: Arc<Primary>,
    pub(crate) store: IntegrationStore,
    pub(crate) pool: PgPool,
    admin_url: String,
    db_name: String,
}

impl TempDb {
    pub(crate) async fn open(prefix: &str) -> Self {
        let (admin_url, db_name, pool, identity) = bootstrap_temp_db(prefix).await;
        let primary = Arc::new(Primary::for_verified_primary(pool.clone(), identity));
        let store = IntegrationStore::from_primary(&primary);
        Self {
            primary,
            store,
            pool,
            admin_url,
            db_name,
        }
    }

    pub(crate) async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    pub(crate) async fn teardown(self) {
        self.store.pool().close().await;
        self.pool.close().await;
        let drop_ddl = format!("DROP DATABASE IF EXISTS {} WITH (FORCE)", self.db_name);
        run_admin_ddl(&self.admin_url, drop_ddl, false).await;
    }
}

async fn run_admin_ddl(admin_url: &str, ddl: String, verify_pg19: bool) {
    let mut conn = PgConnection::connect(admin_url)
        .await
        .expect("connect to disposable PG admin db");
    if verify_pg19 {
        let version: i32 = sqlx::query_scalar("SELECT current_setting('server_version_num')::int")
            .fetch_one(&mut conn)
            .await
            .unwrap();
        assert_eq!(version / 10_000, 19, "PostgreSQL 19 required");
    }
    sqlx::raw_sql(AssertSqlSafe(ddl))
        .execute(&mut conn)
        .await
        .unwrap();
    conn.close().await.unwrap();
}

async fn bootstrap_temp_db(prefix: &str) -> (String, String, PgPool, Identity) {
    let admin_url = std::env::var("CHECKLIST_STORE_TEST_DATABASE_URL")
        .expect("CHECKLIST_STORE_TEST_DATABASE_URL must point to disposable PG 19");
    let port = admin_url
        .strip_prefix("postgresql://postgres@127.0.0.1:")
        .and_then(|s| s.strip_suffix("/checklist_2b?sslmode=disable"))
        .filter(|p| p.parse::<u16>().is_ok())
        .expect("expected loopback checklist_2b URL");
    let db_name = format!("{prefix}_{}", Uuid::new_v4().simple());
    run_admin_ddl(&admin_url, format!("CREATE DATABASE {db_name}"), true).await;

    let db_url = format!("postgresql://postgres@127.0.0.1:{port}/{db_name}?sslmode=disable");
    let pool = PgPoolOptions::new()
        .max_connections(8)
        .connect(&db_url)
        .await
        .expect("connect to temp database");
    checklist_store_core::migrate(&pool, checklist_store_migrations::migrator())
        .await
        .expect("run migrations");
    let identity = Identity {
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
    };
    checklist_store_core::initialize(&pool, identity, InitialMode::Writable)
        .await
        .expect("initialize installation");
    let part = "SELECT checklist.maintain_event_partition(\
        (date_trunc('month', clock_timestamp() AT TIME ZONE 'UTC') + make_interval(months => m))::date,\
        true, $1, $2, NULL, NULL) FROM generate_series(0, 1) AS m";
    sqlx::query(part)
        .bind(identity.server_id)
        .bind(identity.incarnation)
        .execute(&pool)
        .await
        .unwrap();
    (admin_url, db_name, pool, identity)
}

pub(crate) fn conn_input(
    provider: &str,
    host: &str,
    credential_kind: CredentialKind,
) -> CreateConnectionInput {
    CreateConnectionInput {
        created_by: "owner:test".into(),
        expires_at: None,
        reason_code: None,
        initial_state: ConnectionState::Active,
        permission_summary: "Issues read & write".into(),
        missing_permissions: Vec::new(),
        granted_scopes: vec!["issues:write".into()],
        credential: CredentialStorage::Ciphertext {
            key_version: 1,
            ciphertext: b"fake-aead-ciphertext".to_vec(),
        },
        credential_kind,
        setup_method: SetupMethodKind::Token,
        account_display: format!("{provider}-bot"),
        host: host.into(),
        provider_id: provider.into(),
    }
}

pub(crate) fn link_input(
    project_id: &str,
    conn_id: &str,
    coords: (&str, &str, &str),
    start_mode: StartMode,
    per_run_cap: i32,
    filters: LinkFilterConfig,
) -> CreateLinkInput {
    let (provider, host, scope) = coords;
    CreateLinkInput {
        created_by: "owner:test".into(),
        webhook_secret_ciphertext: None,
        write_back_config: json!({"close_on_done": true}),
        activity_notes_enabled: true,
        per_run_cap,
        start_mode,
        filters,
        triage_id: None,
        epic_name_template: None,
        epic_id: None,
        epic_mode: EpicMode::CreateOnFirstItem,
        project_id: project_id.into(),
        visibility: ExternalVisibility::Private,
        scope_display: scope.into(),
        external_scope: scope.into(),
        host: host.into(),
        provider_id: provider.into(),
        connection_id: conn_id.into(),
    }
}
