//! Disposable PostgreSQL 19 tests for atomic CAS OAuth credential rotation (`CL-1031`).

use checklist_integration_core::{CredentialKind, SetupMethodKind};
use checklist_store_integrations::{CredentialStorage, EditConnectionInput};
use time::OffsetDateTime;

use super::fixture::{PgFixture, sample_connection_input};

#[tokio::test]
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
