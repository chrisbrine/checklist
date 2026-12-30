//! Shared disposable PG 19 and store seeding helpers for integration tests.

use std::sync::Arc;

use checklist_integration_core::{
    CredentialKind, ExternalVisibility, LinkFilterConfig, SetupMethodKind, StartMode,
};
use checklist_store_core::Primary;
use checklist_store_integrations::{
    ConnectionState, CreateConnectionInput, CreateLinkInput, CredentialStorage, EpicMode,
    IntegrationStore,
};
use checklist_test_pg::IntegrationTempDb;
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool};

pub(crate) struct TempDb {
    pub(crate) primary: Arc<Primary>,
    pub(crate) store: IntegrationStore,
    pub(crate) pool: PgPool,
    temp_db: IntegrationTempDb,
}

impl TempDb {
    pub(crate) async fn open(prefix: &str) -> Self {
        let _ = tokio::runtime::Handle::current();
        let temp_db = IntegrationTempDb::try_open(prefix, 8, true)
            .await
            .expect("CHECKLIST_STORE_TEST_DATABASE_URL must point to disposable PG 19");
        let pool = temp_db.pool.clone();
        let primary = Arc::new(Primary::for_verified_primary(pool.clone(), temp_db.identity));
        let store = IntegrationStore::from_primary(&primary);
        Self {
            primary,
            store,
            pool,
            temp_db,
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
        self.temp_db.teardown().await;
    }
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
