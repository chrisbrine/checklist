//! Disposable PostgreSQL 19 tests for atomic CAS OAuth credential rotation (`CL-1031`).

use checklist_integration_core::{CredentialKind, SetupMethodKind};
use checklist_store_integrations::{
    CredentialStorage, EditConnectionInput, RotateOAuthCredentialInput,
};
use time::OffsetDateTime;

use super::fixture::{PgFixture, sample_connection_input};

#[checklist_test_pg::integration_test]
async fn rotate_connection_credential_cas_keeps_revision_and_skips_stale_or_revoked() {
    let fx = PgFixture::open().await;
    let exp1 = OffsetDateTime::from_unix_timestamp(1_900_000_000).unwrap();
    let exp2 = OffsetDateTime::from_unix_timestamp(1_915_897_600).unwrap();
    let ct1 = b"OAUTH-BUNDLE-CIPHERTEXT-V1".to_vec();
    let ct2 = b"OAUTH-BUNDLE-CIPHERTEXT-V2".to_vec();

    let mut input = sample_connection_input("github", "api.github.com");
    input.setup_method = SetupMethodKind::Token;
    input.credential_kind = CredentialKind::OauthToken;
    input.credential = CredentialStorage::Ciphertext {
        ciphertext: ct1.clone(),
        key_version: 1,
    };
    input.expires_at = Some(exp1);
    let conn = fx.store.create_connection(&input).await.unwrap();
    let meta1 = fx
        .store
        .load_connection_ciphertext_meta(&conn.id)
        .await
        .unwrap()
        .expect("active ciphertext meta");
    assert_eq!(
        (meta1.ciphertext, meta1.key_version, meta1.expires_at),
        (ct1.clone(), 1, Some(exp1))
    );

    assert!(
        fx.store
            .rotate_connection_credential(&conn.id, &ct1, &ct2, 2, Some(exp2))
            .await
            .unwrap()
    );
    let after_rot = fx.store.get_connection(&conn.id).await.unwrap();
    assert_eq!(
        (
            after_rot.revision,
            after_rot.credential_key_version,
            after_rot.expires_at
        ),
        (1, Some(2), Some(exp2))
    );

    let (rev, ct3) = assert_owner_reconnect_blocks_stale_cas(&fx, &conn.id, &ct2, exp1).await;
    let (rev, ct_pat) = assert_kind_switch_skips_oauth_rotation(&fx, &conn.id, rev, &ct3).await;
    assert_revoked_and_vault_return_none(&fx, &conn.id, rev, &ct_pat).await;
    fx.teardown().await;
}

async fn assert_kind_switch_skips_oauth_rotation(
    fx: &PgFixture,
    conn_id: &str,
    rev: i64,
    prev_oauth_ct: &[u8],
) -> (i64, Vec<u8>) {
    let pat_ct = b"OWNER-SWITCHED-TO-FINE-GRAINED-PAT".to_vec();
    let edited = fx
        .store
        .edit_connection(&EditConnectionInput {
            id: conn_id.into(),
            expected_revision: rev,
            account_display: None,
            credential: Some((
                CredentialKind::FineGrainedPat,
                CredentialStorage::Ciphertext {
                    ciphertext: pat_ct.clone(),
                    key_version: 2,
                },
            )),
            granted_scopes: None,
            missing_permissions: None,
            permission_summary: None,
            expires_at: Some(None),
            last_checked_at: None,
        })
        .await
        .unwrap();
    assert!(
        fx.store
            .load_connection_ciphertext_meta(conn_id)
            .await
            .unwrap()
            .is_none()
    );
    for expected in [prev_oauth_ct, pat_ct.as_slice()] {
        assert!(
            !fx.store
                .rotate_connection_credential(conn_id, expected, b"BAD-OAUTH-OVERWRITE", 2, None)
                .await
                .unwrap()
        );
    }
    let stored = fx
        .store
        .load_connection_credential(conn_id)
        .await
        .unwrap()
        .expect("owner PAT ciphertext preserved");
    assert_eq!(
        stored,
        CredentialStorage::Ciphertext {
            ciphertext: pat_ct.clone(),
            key_version: 2,
        }
    );
    (edited.revision, pat_ct)
}

async fn assert_owner_reconnect_blocks_stale_cas(
    fx: &PgFixture,
    conn_id: &str,
    stale_ct: &[u8],
    stale_exp: OffsetDateTime,
) -> (i64, Vec<u8>) {
    let ct3 = b"OWNER-RECONNECT-CIPHERTEXT-V3".to_vec();
    let edited = fx
        .store
        .edit_connection(&EditConnectionInput {
            id: conn_id.into(),
            expected_revision: 1,
            account_display: None,
            credential: Some((
                CredentialKind::OauthToken,
                CredentialStorage::Ciphertext {
                    ciphertext: ct3.clone(),
                    key_version: 2,
                },
            )),
            granted_scopes: None,
            missing_permissions: None,
            permission_summary: None,
            expires_at: Some(None),
            last_checked_at: None,
        })
        .await
        .unwrap();
    assert_eq!(edited.revision, 2);

    let stale = fx
        .store
        .rotate_connection_credential(conn_id, stale_ct, b"STALE-OVERWRITE", 2, Some(stale_exp))
        .await
        .unwrap();
    assert!(!stale);
    let meta = fx
        .store
        .load_connection_ciphertext_meta(conn_id)
        .await
        .unwrap()
        .expect("owner ciphertext preserved");
    assert_eq!((meta.ciphertext, meta.expires_at), (ct3.clone(), None));
    (edited.revision, ct3)
}

async fn assert_revoked_and_vault_return_none(fx: &PgFixture, conn_id: &str, rev: i64, ct3: &[u8]) {
    fx.store.revoke_connection(conn_id, rev).await.unwrap();
    assert!(
        fx.store
            .load_connection_ciphertext_meta(conn_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        !fx.store
            .rotate_connection_credential(conn_id, ct3, b"REVOKED-WRITE", 2, None)
            .await
            .unwrap()
    );

    let mut vault_in = sample_connection_input("gitea", "git.example.test");
    vault_in.credential = CredentialStorage::VaultSecret {
        vault_secret_name: "gitea_bot_secret".into(),
    };
    let vault_conn = fx.store.create_connection(&vault_in).await.unwrap();
    assert!(
        fx.store
            .load_connection_ciphertext_meta(&vault_conn.id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        fx.store
            .load_connection_ciphertext_meta("missing-conn")
            .await
            .unwrap()
            .is_none()
    );
}

#[checklist_test_pg::integration_test]
async fn cl1041_saved_oauth_clients_persist_across_disconnect_and_backfill_on_rotation() {
    let fx = PgFixture::open().await;
    assert_eq!(fx.store.get_oauth_client_id("github").await.unwrap(), None);
    for invalid in ["short", "ghp_secret_12345", "bad space id", &"a".repeat(65)] {
        assert!(
            fx.store
                .upsert_oauth_client_id("github", invalid, "owner:test")
                .await
                .is_err()
        );
    }

    let ct1 = b"OAUTH-GH-CT-1".to_vec();
    let (conn1_id, conn1_rev, conn2_id, conn2_rev) = seed_two_github_oauth_rows(&fx, &ct1).await;
    assert_rotation_backfill_and_seed_guard(&fx, &conn1_id, &ct1).await;
    assert_upsert_and_survival_after_revoke(&fx, (&conn1_id, conn1_rev), (&conn2_id, conn2_rev))
        .await;
    fx.teardown().await;
}

async fn seed_two_github_oauth_rows(fx: &PgFixture, ct1: &[u8]) -> (String, i64, String, i64) {
    let mut input = sample_connection_input("github", "api.github.com");
    input.setup_method = SetupMethodKind::Token;
    input.credential_kind = CredentialKind::OauthToken;
    input.credential = CredentialStorage::Ciphertext {
        ciphertext: ct1.to_vec(),
        key_version: 1,
    };
    let conn1 = fx.store.create_connection(&input).await.unwrap();
    input.credential = CredentialStorage::Ciphertext {
        ciphertext: b"OAUTH-GH-CT-OLDER".to_vec(),
        key_version: 1,
    };
    let conn2 = fx.store.create_connection(&input).await.unwrap();
    let preferred = fx
        .store
        .load_provider_oauth_ciphertext("github", Some(&conn1.id))
        .await
        .unwrap()
        .expect("preferred connection ciphertext");
    assert_eq!(
        (preferred.connection_id, preferred.ciphertext),
        (conn1.id.clone(), ct1.to_vec())
    );
    assert!(
        fx.store
            .load_provider_oauth_ciphertext("sentry", Some(&conn1.id))
            .await
            .unwrap()
            .is_none()
    );
    (conn1.id, conn1.revision, conn2.id, conn2.revision)
}

async fn assert_rotation_backfill_and_seed_guard(fx: &PgFixture, conn1_id: &str, ct1: &[u8]) {
    assert!(
        fx.store
            .rotate_oauth_credential(&RotateOAuthCredentialInput {
                connection_id: conn1_id,
                provider_id: "github",
                expected_ciphertext: ct1,
                new_ciphertext: b"OAUTH-GH-CT-2",
                new_key_version: 2,
                new_expires_at: None,
                oauth_client_id: Some("Ov23liBackfilled1"),
            })
            .await
            .unwrap()
    );
    assert_eq!(
        fx.store
            .get_oauth_client_id("github")
            .await
            .unwrap()
            .as_deref(),
        Some("Ov23liBackfilled1")
    );
    assert!(
        !fx.store
            .seed_oauth_client_id_if_absent("github", "Ov23liShouldNotWin", "service:oauth-refresh")
            .await
            .unwrap()
    );
    assert_eq!(
        fx.store
            .get_oauth_client_id("github")
            .await
            .unwrap()
            .as_deref(),
        Some("Ov23liBackfilled1")
    );
}

async fn assert_upsert_and_survival_after_revoke(
    fx: &PgFixture,
    (conn1_id, conn1_rev): (&str, i64),
    (conn2_id, conn2_rev): (&str, i64),
) {
    let sentry_hex = "0123456789abcdef".repeat(4);
    fx.store
        .upsert_oauth_client_id("sentry", &sentry_hex, "owner:test")
        .await
        .unwrap();
    fx.store
        .upsert_oauth_client_id("github", "Ov23liReplaced02", "owner:test")
        .await
        .unwrap();
    assert_eq!(
        fx.store
            .get_oauth_client_id("github")
            .await
            .unwrap()
            .as_deref(),
        Some("Ov23liReplaced02")
    );
    assert_eq!(
        fx.store
            .get_oauth_client_id("sentry")
            .await
            .unwrap()
            .as_deref(),
        Some(sentry_hex.as_str())
    );
    fx.store
        .revoke_connection(conn1_id, conn1_rev)
        .await
        .unwrap();
    fx.store
        .revoke_connection(conn2_id, conn2_rev)
        .await
        .unwrap();
    assert!(
        fx.store
            .load_provider_oauth_ciphertext("github", Some(conn1_id))
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        fx.store
            .get_oauth_client_id("github")
            .await
            .unwrap()
            .as_deref(),
        Some("Ov23liReplaced02")
    );
}
