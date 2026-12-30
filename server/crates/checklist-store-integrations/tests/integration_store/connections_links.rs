//! Disposable PostgreSQL 19 tests for `integration_connections`, `integration_links`,
//! scope uniqueness, revocation, and L3 Epic reference masking (`CL-744`).

use checklist_integration_core::{
    CredentialKind, ExternalActionKind, IntegrationReasonCode, IntegrationRefusalCode,
    LinkCursorState, SetupMethodKind, StartMode,
};
use checklist_store_integrations::{
    ConnectionState, CredentialStorage, EditConnectionInput, EditLinkInput, EpicMode,
    LinkHealthState, LinkState,
};
use checklist_store_projects::epics;
use serde_json::json;

use super::fixture::{PgFixture, owner_actor, sample_connection_input, sample_link_input};

#[checklist_test_pg::integration_test]
async fn connection_crud_vault_validation_and_revocation_cascade() {
    let fx = PgFixture::open().await;
    let conn = fx
        .store
        .create_connection(&sample_connection_input("github", "github.com"))
        .await
        .unwrap();
    assert!(conn.has_ciphertext);
    assert_eq!(conn.credential_key_version, Some(1));
    assert!(conn.vault_secret_name.is_none());
    assert!(matches!(
        fx.store.load_connection_credential(&conn.id).await.unwrap(),
        Some(CredentialStorage::Ciphertext { key_version: 1, .. })
    ));

    let mut bad_vault = sample_connection_input("gitea", "git.example.test");
    bad_vault.credential = CredentialStorage::VaultSecret {
        vault_secret_name: "ghp_1234567890abcdefghijklmnopqrstuvwxyz".into(),
    };
    let refused = fx.store.create_connection(&bad_vault).await.unwrap_err();
    assert_eq!(
        refused.code(),
        IntegrationRefusalCode::IntegrationCredentialInMcpArg.as_str()
    );

    assert_connection_edit(&fx, &conn.id).await;
    assert_connection_health_and_list(&fx, &conn.id).await;
    assert_connection_revoke_erases_credentials(&fx, &conn.id).await;
    fx.teardown().await;
}

async fn assert_connection_edit(fx: &PgFixture, conn_id: &str) {
    let stale = fx
        .store
        .edit_connection(&EditConnectionInput {
            id: conn_id.into(),
            expected_revision: 99,
            account_display: Some("renamed".into()),
            credential: None,
            granted_scopes: None,
            missing_permissions: None,
            permission_summary: None,
            expires_at: None,
            last_checked_at: None,
        })
        .await
        .unwrap_err();
    assert_eq!(stale.code(), "REVISION_CONFLICT");

    let edited = fx
        .store
        .edit_connection(&EditConnectionInput {
            id: conn_id.into(),
            expected_revision: 1,
            account_display: Some("acme-app".into()),
            credential: Some((
                CredentialKind::VaultReference,
                CredentialStorage::VaultSecret {
                    vault_secret_name: "github/acme-app".into(),
                },
            )),
            granted_scopes: Some(vec!["issues:read".into()]),
            missing_permissions: Some(vec!["issues:write".into()]),
            permission_summary: Some("Read-only".into()),
            expires_at: None,
            last_checked_at: None,
        })
        .await
        .unwrap();
    assert_eq!(edited.credential_kind, CredentialKind::VaultReference);
    assert_eq!(edited.setup_method, SetupMethodKind::VaultReference);
    assert_eq!(
        (
            edited.revision,
            edited.has_ciphertext,
            edited.vault_secret_name.as_deref()
        ),
        (2, false, Some("github/acme-app"))
    );
}

async fn assert_connection_health_and_list(fx: &PgFixture, conn_id: &str) {
    let bad_health = fx
        .store
        .set_connection_health(
            conn_id,
            ConnectionState::NeedsAttention,
            Some(IntegrationReasonCode::ScopeNotFound),
            &[],
        )
        .await
        .unwrap_err();
    assert_eq!(bad_health.code(), "INVALID_INPUT");

    let degraded = fx
        .store
        .set_connection_health(
            conn_id,
            ConnectionState::NeedsAttention,
            Some(IntegrationReasonCode::CredentialRejected),
            &["issues:write".into()],
        )
        .await
        .unwrap();
    assert_eq!(degraded.state, ConnectionState::NeedsAttention);
    let counts = (
        fx.store
            .list_connections(Some("github"), Some(ConnectionState::NeedsAttention), 50)
            .await
            .unwrap()
            .len(),
        fx.store
            .list_connections(None, Some(ConnectionState::NeedsAttention), 50)
            .await
            .unwrap()
            .len(),
        fx.store
            .list_connections(Some("github"), None, 50)
            .await
            .unwrap()
            .len(),
        fx.store
            .list_connections(None, None, 50)
            .await
            .unwrap()
            .len(),
    );
    assert_eq!(counts, (1, 1, 1, 1));
    fx.store
        .set_connection_health(conn_id, ConnectionState::Active, None, &[])
        .await
        .unwrap();
}

async fn assert_connection_revoke_erases_credentials(fx: &PgFixture, conn_id: &str) {
    let link = fx
        .store
        .create_link(&sample_link_input(conn_id, "proj-a", "acme/app", None))
        .await
        .unwrap();
    let (task_id, item_id) = fx.import_created(&link.id, "101").await;
    fx.enqueue_done_action(
        (conn_id, &link.id),
        (&task_id, &item_id),
        ExternalActionKind::CloseCompleted,
        "revoke-test-marker-1",
    )
    .await;

    let current = fx.store.get_connection(conn_id).await.unwrap();
    let outcome = fx
        .store
        .revoke_connection(conn_id, current.revision)
        .await
        .unwrap();
    let cred_none = fx
        .store
        .load_connection_credential(conn_id)
        .await
        .unwrap()
        .is_none();
    let link_state = fx.store.get_link(&link.id).await.unwrap().state;
    let raw_null: bool = sqlx::query_scalar(
        "SELECT credential_ciphertext IS NULL AND credential_key_version IS NULL
                AND vault_secret_name IS NULL
         FROM checklist.integration_connections WHERE id = $1",
    )
    .bind(conn_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        (
            outcome.connection.state,
            outcome.links_marked_no_account,
            outcome.actions_canceled,
            cred_none,
            link_state,
            raw_null,
        ),
        (
            ConnectionState::Revoked,
            1,
            1,
            true,
            LinkState::NoAccount,
            true
        )
    );
}

#[checklist_test_pg::integration_test]
async fn link_scope_uniqueness_epic_protection_and_secret_masking() {
    let fx = PgFixture::open().await;
    let epic_id = fx.seed_epic("proj-a", "Seed Epic").await;
    let mut conn_in = sample_connection_input("github", "github.com");
    conn_in.credential = CredentialStorage::VaultSecret {
        vault_secret_name: "vault-secret-unindexed-744".into(),
    };
    let conn = fx.store.create_connection(&conn_in).await.unwrap();

    let mut link_in = sample_link_input(&conn.id, "proj-a", "acme/unique-repo", Some(&epic_id));
    link_in.webhook_secret_ciphertext = Some(b"WEBHOOK-SECRET-MUST-BE-MASKED".to_vec());
    let link = fx.store.create_link(&link_in).await.unwrap();

    // Same scope in a second project MUST be refused with INTEGRATION_SCOPE_ALREADY_LINKED.
    let dup = fx
        .store
        .create_link(&sample_link_input(
            &conn.id,
            "proj-b",
            "acme/unique-repo",
            None,
        ))
        .await
        .unwrap_err();
    assert_eq!(
        dup.code(),
        IntegrationRefusalCode::IntegrationScopeAlreadyLinked.as_str()
    );

    // Per-link error does not taint connection state.
    let sick = fx
        .store
        .set_link_health(
            &link.id,
            LinkHealthState::NeedsAttention,
            Some(IntegrationReasonCode::ScopeNotFound),
        )
        .await
        .unwrap();
    assert_eq!(sick.health_state, LinkHealthState::NeedsAttention);
    assert_eq!(
        fx.store.get_connection(&conn.id).await.unwrap().state,
        ConnectionState::Active
    );

    assert_epic_ref_guards_and_masking(&fx, &epic_id).await;
    let edited_rev = assert_link_cursor_and_edit(&fx, &link.id, &epic_id).await;
    assert_link_remove_and_relink(&fx, &conn.id, &link.id, edited_rev).await;
    fx.teardown().await;
}

async fn assert_epic_ref_guards_and_masking(fx: &PgFixture, epic_id: &str) {
    // epic_delete MUST refuse with EPIC_REFERENCED while referenced by integration_links.
    let mut tx = fx.pool.begin().await.unwrap();
    let actor = owner_actor();
    let mut events = Vec::new();
    let err = epics::delete(
        &mut tx,
        "proj-a",
        &json!({ "epic_id": epic_id, "expected_revision": 1 }),
        &actor,
        &mut events,
    )
    .await
    .unwrap_err();
    tx.rollback().await.unwrap();
    assert!(matches!(
        err,
        checklist_store_projects::Fault::Rule("EPIC_REFERENCED", _)
    ));

    // Neither connection credentials nor masked webhook_secret_ciphertext may appear in epic_ref_targets.
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.epic_ref_targets
         WHERE target LIKE '%vault-secret-unindexed-744%'
            OR target LIKE '%WEBHOOK-SECRET-MUST-BE-MASKED%'
            OR target LIKE '%574542484f4f4b%'",
    )
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert_eq!(
        leaked, 0,
        "credential or webhook secret leaked into epic_ref_targets"
    );
}

async fn assert_link_cursor_and_edit(fx: &PgFixture, link_id: &str, epic_id: &str) -> i64 {
    let locked = fx
        .store
        .update_link_cursor(
            link_id,
            &LinkCursorState::default(),
            Some(&json!({"new": 1})),
            true,
        )
        .await
        .unwrap();
    assert!(locked.start_mode_locked);

    let refused = fx
        .store
        .edit_link(&EditLinkInput {
            id: link_id.into(),
            expected_revision: locked.revision,
            epic_mode: None,
            epic_id: None,
            epic_name_template: None,
            filters: None,
            start_mode: Some(StartMode::OnlyNew),
            write_back_config: Some(json!({})),
            activity_notes_enabled: Some(false),
            per_run_cap: Some(10),
        })
        .await
        .unwrap_err();
    assert_eq!(refused.code(), "INVALID_INPUT");

    let edited = fx
        .store
        .edit_link(&EditLinkInput {
            id: link_id.into(),
            expected_revision: locked.revision,
            epic_mode: Some(EpicMode::Existing),
            epic_id: Some(Some(epic_id.into())),
            epic_name_template: None,
            filters: None,
            start_mode: None,
            write_back_config: Some(json!({})),
            activity_notes_enabled: Some(false),
            per_run_cap: Some(15),
        })
        .await
        .unwrap();
    assert_eq!(
        (
            edited.per_run_cap,
            fx.store
                .list_links_for_project("proj-a")
                .await
                .unwrap()
                .len(),
            fx.store.list_active_links().await.unwrap().len(),
        ),
        (15, 1, 1)
    );
    edited.revision
}

async fn assert_link_remove_and_relink(fx: &PgFixture, conn_id: &str, link_id: &str, rev: i64) {
    let removed = fx.store.remove_link(link_id, rev).await.unwrap();
    assert_eq!(
        (removed.link.removed_at.is_some(), removed.actions_canceled),
        (true, 0)
    );
    let secret_cleared: bool = sqlx::query_scalar(
        "SELECT webhook_secret_ciphertext IS NULL FROM checklist.integration_links WHERE id = $1",
    )
    .bind(link_id)
    .fetch_one(&fx.pool)
    .await
    .unwrap();
    assert!(secret_cleared);

    let mut input = sample_link_input(conn_id, "proj-b", "acme/unique-repo", None);
    input.start_mode = StartMode::OnlyNew;
    let relinked = fx.store.create_link(&input).await.unwrap();
    assert_eq!(relinked.project_id, "proj-b");
    assert_eq!(relinked.initial_cutoff_at, Some(relinked.created_at));
}

#[checklist_test_pg::integration_test]
async fn oauth_rotation_replaces_method_and_expiry_together() {
    let fx = PgFixture::open().await;
    let mut input = sample_connection_input("github", "api.github.com");
    input.setup_method = SetupMethodKind::AppFlow;
    input.credential_kind = CredentialKind::GithubAppInstallation;
    let original = fx.store.create_connection(&input).await.unwrap();
    let expires = time::OffsetDateTime::from_unix_timestamp(1900000000).unwrap();
    let changed = fx
        .store
        .edit_connection(&EditConnectionInput {
            id: original.id.clone(),
            expected_revision: original.revision,
            account_display: None,
            credential: Some((CredentialKind::OauthToken, input.credential)),
            granted_scopes: None,
            missing_permissions: None,
            permission_summary: None,
            expires_at: Some(Some(expires)),
            last_checked_at: None,
        })
        .await
        .unwrap();
    assert_eq!(changed.credential_kind, CredentialKind::OauthToken);
    assert_eq!(changed.setup_method, SetupMethodKind::Token);
    assert_eq!(changed.expires_at, Some(expires));
    assert!(changed.has_ciphertext);
    fx.teardown().await;
}
