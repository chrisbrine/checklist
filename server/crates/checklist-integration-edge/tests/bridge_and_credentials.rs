//! Integration tests for authenticated private routes, AEAD credential custody,
//! mode-0600 key files, single-use handle staging and TLS bridge authentication.

#[path = "support/files_tls.rs"]
mod files_tls;
mod support;

use std::collections::BTreeMap;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_integration_core::CredentialKind;
use checklist_integration_edge::{
    BridgeSecret, ConsumeHandleInput, CredentialAad, CredentialHandleStore, EdgeClientConfig,
    EdgeClientError, EdgeError, HANDLE_TTL_SECONDS, HandleBinding, IntegrationEdgeClient,
    IntegrationKeyRing, KeyFileError, ROUTE_HEALTH, SecretString, SignedRequestParts,
    StagedSecretInput,
};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use files_tls::{TempDirGuard, make_loopback_tls, write_mode_file};
use support::{EdgeHarnessOpts, build_fake_registry, spawn_edge};

#[test]
fn key_file_enforces_mode_0600_rotation_and_aead_aad_integrity() {
    let tmp = TempDirGuard::new("edge-keyfile");
    let broad_path = tmp.path.join("broad.key");
    write_mode_file(&broad_path, &[0x11u8; 32], 0o644);
    #[cfg(unix)]
    assert_eq!(
        IntegrationKeyRing::load_file(&broad_path).unwrap_err(),
        KeyFileError::PermissionsTooBroad
    );

    let v1_key = URL_SAFE_NO_PAD.encode([0x21u8; 32]);
    let v2_key = URL_SAFE_NO_PAD.encode([0x22u8; 32]);
    let rotated_path = tmp.path.join("rotated.key");
    write_mode_file(
        &rotated_path,
        format!("v1:{v1_key}\nv2:{v2_key}\n").as_bytes(),
        0o600,
    );
    let ring_v1 = IntegrationKeyRing::from_single_key(1, [0x21u8; 32]).unwrap();
    let ring_v2 = IntegrationKeyRing::load_file(&rotated_path).unwrap();
    assert_eq!(ring_v2.active_version(), 2);

    let aad = CredentialAad {
        server_id: Uuid::new_v4(),
        store_incarnation: Uuid::new_v4(),
        connection_id: "conn-1",
        provider_id: "fakegit",
    };
    let sealed_v1 = ring_v1.encrypt(&aad, b"ghp_secret_value_123").unwrap();
    assert_eq!(sealed_v1.key_version, 1);
    assert!(!String::from_utf8_lossy(&sealed_v1.ciphertext).contains("ghp_secret"));
    assert_eq!(
        ring_v2
            .decrypt(&aad, &sealed_v1.ciphertext)
            .unwrap()
            .expose(),
        "ghp_secret_value_123"
    );
    assert_aead_rejects_tamper_and_wrong_aad(&ring_v2, &aad, &sealed_v1.ciphertext);
}

fn assert_aead_rejects_tamper_and_wrong_aad(
    ring: &IntegrationKeyRing,
    aad: &CredentialAad<'_>,
    ciphertext: &[u8],
) {
    let mut tampered = ciphertext.to_vec();
    let last = tampered.len() - 1;
    tampered[last] ^= 0xff;
    assert_eq!(
        ring.decrypt(aad, &tampered).unwrap_err(),
        EdgeError::CredentialDecryptFailed
    );
    let bad_aads = [
        CredentialAad {
            connection_id: "conn-2",
            ..*aad
        },
        CredentialAad {
            provider_id: "other",
            ..*aad
        },
        CredentialAad {
            store_incarnation: Uuid::new_v4(),
            ..*aad
        },
    ];
    for bad in bad_aads {
        assert_eq!(
            ring.decrypt(&bad, ciphertext).unwrap_err(),
            EdgeError::CredentialDecryptFailed
        );
    }
}

fn stage_test_secret(
    store: &CredentialHandleStore,
    keys: &IntegrationKeyRing,
    binding: HandleBinding,
    secret: &str,
    now: OffsetDateTime,
) -> String {
    store
        .stage(
            keys,
            binding,
            StagedSecretInput {
                credential_kind: CredentialKind::FineGrainedPat,
                secret: SecretString::new(secret.to_owned()),
                host: "fake.example.test".to_owned(),
                account_hint: None,
                expires_at: None,
                oauth_client_id: None,
            },
            now,
        )
        .unwrap()
        .handle
}

#[test]
fn credential_handle_is_single_use_caller_bound_and_expires_after_5_minutes() {
    let keys = IntegrationKeyRing::from_single_key(1, [0x55u8; 32]).unwrap();
    let store = CredentialHandleStore::new();
    let now = OffsetDateTime::from_unix_timestamp(1_798_200_000).unwrap();
    let binding = HandleBinding {
        server_id: Uuid::new_v4(),
        store_incarnation: Uuid::new_v4(),
        caller_principal: "owner:mac-1".into(),
        provider_id: "fakegit".into(),
    };
    let handle = stage_test_secret(&store, &keys, binding.clone(), "tok_once", now);
    let wrong = ConsumeHandleInput {
        binding: HandleBinding {
            caller_principal: "agent:intruder".into(),
            ..binding.clone()
        },
        connection_id: "conn-1",
        handle: &handle,
    };
    assert_eq!(
        store.consume(&keys, &wrong, now),
        Err(EdgeError::CredentialHandleInvalid)
    );

    let valid = ConsumeHandleInput {
        binding: binding.clone(),
        connection_id: "conn-1",
        handle: &handle,
    };
    let consumed = store.consume(&keys, &valid, now).unwrap();
    assert_eq!(
        store.consume(&keys, &valid, now),
        Err(EdgeError::CredentialHandleInvalid)
    );
    assert_decrypted_handle(
        &keys,
        &binding,
        "conn-1",
        &consumed.encrypted.ciphertext,
        "tok_once",
    );

    let exp_handle = stage_test_secret(&store, &keys, binding.clone(), "tok_exp", now);
    let expired = ConsumeHandleInput {
        binding,
        connection_id: "conn-exp",
        handle: &exp_handle,
    };
    let after_ttl = now + Duration::seconds(HANDLE_TTL_SECONDS + 1);
    assert_eq!(
        store.consume(&keys, &expired, after_ttl),
        Err(EdgeError::CredentialHandleInvalid)
    );
}

fn assert_decrypted_handle(
    keys: &IntegrationKeyRing,
    binding: &HandleBinding,
    connection_id: &str,
    ciphertext: &[u8],
    expected: &str,
) {
    let aad = CredentialAad {
        server_id: binding.server_id,
        store_incarnation: binding.store_incarnation,
        connection_id,
        provider_id: &binding.provider_id,
    };
    assert_eq!(keys.decrypt(&aad, ciphertext).unwrap().expose(), expected);
}

#[tokio::test]
async fn private_bridge_refuses_missing_wrong_auth_and_encoded_paths_over_tls() {
    let registry = build_fake_registry("fakegit", "fake.example.test", "tok_live", b"abc".to_vec());
    let tls = make_loopback_tls().await;
    let ca_pem = tls.1.clone();
    let edge = spawn_edge(EdgeHarnessOpts {
        registry,
        vault: None,
        app_flow_exchangers: BTreeMap::new(),
        tls: Some(tls),
    })
    .await;

    let health = edge.client.health().await.expect("valid bridge auth works");
    assert!(health.ready);
    assert_eq!(health.server_id, edge.server_id);
    assert_eq!(health.store_incarnation, edge.store_incarnation);
    assert_eq!(health.registered_providers, vec!["fakegit"]);

    let raw_http = reqwest::Client::builder()
        .tls_certs_only(reqwest::Certificate::from_pem_bundle(&ca_pem).unwrap())
        .build()
        .unwrap();
    let missing = raw_http
        .get(format!("{}{ROUTE_HEALTH}", edge.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status().as_u16(), 401);
    assert_eq!(missing.headers().get("cache-control").unwrap(), "no-store");

    let encoded = raw_http
        .get(format!(
            "{}/internal/integration-edge/%68ealth",
            edge.base_url
        ))
        .send()
        .await
        .unwrap();
    assert!(matches!(encoded.status().as_u16(), 400 | 404));

    let wrong_secret =
        BridgeSecret::from_bytes(b"different-bridge-secret-32-bytes-minimum!".to_vec()).unwrap();
    let mut bad_cfg = EdgeClientConfig::new(edge.base_url.clone(), wrong_secret);
    bad_cfg.fleet_ca_pem = Some(ca_pem);
    let bad_client = IntegrationEdgeClient::new(bad_cfg).unwrap();
    assert!(matches!(
        bad_client.health().await,
        Err(EdgeClientError::EdgeRefused { status: 403, .. })
    ));

    let query_url = format!("{}{ROUTE_HEALTH}?extra=1", edge.base_url);
    let ts = OffsetDateTime::now_utc().unix_timestamp();
    let sig = BridgeSecret::from_bytes(b"bridge-secret-32-bytes-minimum-test-key!".to_vec())
        .unwrap()
        .sign_request("GET", ROUTE_HEALTH, ts, b"");
    let query_resp = raw_http
        .get(query_url)
        .header("x-checklist-edge-timestamp", ts.to_string())
        .header("x-checklist-edge-signature", sig)
        .send()
        .await
        .unwrap();
    assert_eq!(query_resp.status().as_u16(), 400);
}

#[test]
fn bridge_verify_rejects_extreme_timestamps_without_panic_or_wraparound_bypass() {
    let secret = BridgeSecret::from_bytes(vec![0x99u8; 32]).unwrap();
    let now = OffsetDateTime::from_unix_timestamp(1_798_200_000).unwrap();
    let wrap_ts = now.unix_timestamp().wrapping_sub(i64::MIN);
    for ts in [i64::MIN, i64::MAX, wrap_ts, now.unix_timestamp() - 301] {
        let ts_str = ts.to_string();
        let sig = secret.sign_request("GET", ROUTE_HEALTH, ts, b"");
        let parts = SignedRequestParts {
            method: "GET",
            raw_path: ROUTE_HEALTH,
            timestamp_header: Some(&ts_str),
            signature_header: Some(&sig),
            body: b"",
        };
        assert_eq!(
            secret.verify_request(&parts, now),
            Err(EdgeError::AuthInvalid),
            "extreme timestamp {ts} must be rejected without panic or wraparound bypass"
        );
    }

    let ok_ts = now.unix_timestamp();
    let ok_ts_str = ok_ts.to_string();
    let qpath = "/internal/integration-edge/health?extra=1";
    let qsig = secret.sign_request("GET", qpath, ok_ts, b"");
    let qparts = SignedRequestParts {
        method: "GET",
        raw_path: qpath,
        timestamp_header: Some(&ok_ts_str),
        signature_header: Some(&qsig),
        body: b"",
    };
    assert_eq!(
        secret.verify_request(&qparts, now),
        Err(EdgeError::AuthInvalid)
    );
}
