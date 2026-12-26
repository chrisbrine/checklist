//! Runtime pool isolation, fencing, and startup incarnation checks for `Store::integrations()`.

use std::time::Duration;

use checklist_store_core::postgres::INTEGRATION_POOL_MAX_CONNECTIONS;
use checklist_store_integrations::{
    ConnectionState, CreateConnectionInput, CreateLinkInput, CredentialKind, CredentialStorage,
    EpicMode, ExternalVisibility, LinkFilterConfig, LinkState, SetupMethodKind, StartMode,
};
use serde_json::json;

use super::{Fixture, PROJECT, fresh_key, identity};
use crate::admission::AdmissionKey;
use crate::base::InitialMode;

#[tokio::test]
async fn integration_pool_is_bounded_to_four_and_isolated_from_main_pool() {
    let fixture = Fixture::ordinary().await;
    let int_pool = fixture.store.integrations().pool();
    assert_eq!(
        int_pool.options().get_max_connections(),
        INTEGRATION_POOL_MAX_CONNECTIONS
    );
    assert_eq!(INTEGRATION_POOL_MAX_CONNECTIONS, 4);

    let mut guards = Vec::new();
    for _ in 0..4 {
        guards.push(int_pool.acquire().await.expect("acquire integration conn"));
    }

    let fifth = tokio::time::timeout(Duration::from_millis(250), int_pool.acquire()).await;
    assert!(
        fifth.is_err(),
        "5th connection must wait behind the 4-connection bound"
    );

    let main_alive: i32 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&fixture.pool)
        .await
        .expect("main pool remains responsive while integration pool is saturated");
    assert_eq!(main_alive, 1);

    drop(guards);

    fixture.store.block_primary();
    let fenced = fixture
        .store
        .integrations()
        .list_active_links()
        .await
        .expect_err("blocked primary must fence integration store");
    assert_eq!(fenced.code(), "STORE_FENCED");
    drop_fixture_db(fixture).await;
}

#[tokio::test]
async fn recover_fenced_and_restart_pause_active_integration_links() {
    let fixture = Fixture::open(identity(), &fresh_key(), InitialMode::Writable).await;
    let link_id = seed_runtime_link(&fixture).await;

    fixture.store.restart_http_operations().await.unwrap();
    assert_eq!(
        fixture
            .store
            .integrations()
            .get_link(&link_id)
            .await
            .unwrap()
            .state,
        LinkState::Active
    );

    fixture.store.fence().await.unwrap();
    let approval = checklist_store_admission::promotion::RecoveryFence {
        previous: fixture.store.identity(),
    };
    let recovered = crate::base::fixture::recover_fenced(
        &fixture.store,
        &approval,
        uuid::Uuid::new_v4(),
        AdmissionKey::new(&fresh_key()),
    )
    .await
    .unwrap();
    let state: String =
        sqlx::query_scalar("SELECT state FROM checklist.integration_links WHERE id = $1")
            .bind(&link_id)
            .fetch_one(recovered.integrations().pool())
            .await
            .unwrap();
    assert_eq!(state, "paused_restore");
    recovered.integrations().pool().close().await;
    drop_fixture_db(fixture).await;
}

#[tokio::test]
async fn shared_integration_store_uses_single_four_connection_pool_and_fences_together() {
    let fixture = Fixture::ordinary().await;
    let open = || {
        crate::base::Store::with_shared_integrations(
            fixture.pool.clone(),
            fixture.store.identity(),
            AdmissionKey::new(&fresh_key()),
            fixture.store.integrations().clone(),
        )
    };
    let (worker_store, hint_store) = (open(), open());
    assert_eq!(
        worker_store
            .integrations()
            .pool()
            .options()
            .get_max_connections(),
        INTEGRATION_POOL_MAX_CONNECTIONS
    );

    let mut guards = Vec::new();
    for _ in 0..4 {
        guards.push(fixture.store.integrations().pool().acquire().await.unwrap());
    }
    let blocked = tokio::time::timeout(
        Duration::from_millis(250),
        worker_store.integrations().pool().acquire(),
    )
    .await;
    assert!(
        blocked.is_err(),
        "worker_store must share the same 4-conn pool"
    );
    drop(guards);

    let conn = worker_store.integrations().pool().acquire().await.unwrap();
    drop(conn);

    fixture.store.block_primary();
    let w_err = worker_store
        .integrations()
        .list_active_links()
        .await
        .unwrap_err();
    let h_err = hint_store
        .integrations()
        .list_active_links()
        .await
        .unwrap_err();
    assert_eq!(
        (w_err.code(), h_err.code()),
        ("STORE_FENCED", "STORE_FENCED")
    );
    drop_fixture_db(fixture).await;
}

async fn drop_fixture_db(fixture: Fixture) {
    let db_name = fixture
        .url
        .rsplit('/')
        .next()
        .and_then(|s| s.split('?').next())
        .expect("fixture database name")
        .to_owned();
    assert!(db_name.starts_with("cl2b_"));
    fixture.store.integrations().pool().close().await;
    fixture.pool.close().await;
    let admin_url = std::env::var(super::BASE_URL).expect("base test database url");
    let admin = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&admin_url)
        .await
        .unwrap();
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!(
        "DROP DATABASE IF EXISTS {db_name} WITH (FORCE)"
    )))
    .execute(&admin)
    .await
    .unwrap();
    admin.close().await;
}

async fn seed_runtime_link(fixture: &Fixture) -> String {
    let conn = fixture
        .store
        .integrations()
        .create_connection(&CreateConnectionInput {
            provider_id: "github".into(),
            host: "github.com".into(),
            account_display: "bot".into(),
            setup_method: SetupMethodKind::Token,
            credential_kind: CredentialKind::FineGrainedPat,
            credential: CredentialStorage::VaultSecret {
                vault_secret_name: "github/bot".into(),
            },
            granted_scopes: vec!["issues:read".into()],
            missing_permissions: Vec::new(),
            permission_summary: "Read".into(),
            initial_state: ConnectionState::Active,
            reason_code: None,
            expires_at: None,
            created_by: "owner:test".into(),
        })
        .await
        .unwrap();
    fixture
        .store
        .integrations()
        .create_link(&CreateLinkInput {
            connection_id: conn.id,
            provider_id: "github".into(),
            host: "github.com".into(),
            external_scope: "org/repo".into(),
            scope_display: "org/repo".into(),
            visibility: ExternalVisibility::Private,
            project_id: PROJECT.into(),
            epic_mode: EpicMode::CreateOnFirstItem,
            epic_id: None,
            epic_name_template: Some("GitHub".into()),
            triage_id: None,
            filters: LinkFilterConfig::default(),
            start_mode: StartMode::AllOpen,
            write_back_config: json!({}),
            activity_notes_enabled: true,
            per_run_cap: 25,
            webhook_secret_ciphertext: None,
            created_by: "owner:test".into(),
        })
        .await
        .unwrap()
        .id
}
