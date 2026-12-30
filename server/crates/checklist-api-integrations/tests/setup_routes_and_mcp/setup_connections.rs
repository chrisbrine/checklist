//! Owner-signed HTTP connection, staging, rotation, disconnect & interval settings tests.

use axum::body::to_bytes;
use checklist_api_integrations::error::ApiError;
use checklist_domain::identity::Audience;
use checklist_store_core::Error as StoreError;
use serde_json::{Value, json};
use std::time::Duration;

use super::fixture::TestHarness;
use super::fixture_edge::{INSTALL_MISSING_TOKEN, ROTATED_GH_TOKEN, VALID_GH_TOKEN};

#[checklist_test_pg::integration_test]
async fn owner_staging_connect_edit_and_disconnect_lifecycle() {
    let h = TestHarness::open().await;

    let (st, providers) = h
        .http_get("/v1/queries/integration_providers", &h.owner_token)
        .await;
    assert_eq!(st, 200);
    assert_eq!(providers["data"]["registry_version"], 1);
    assert_eq!(providers["data"]["providers"].as_array().unwrap().len(), 3);

    let conn_id = stage_and_connect_owner(&h, VALID_GH_TOKEN, "active").await;
    verify_stale_and_valid_rotation(&h, &conn_id).await;
    let _miss_id = stage_and_connect_owner(&h, INSTALL_MISSING_TOKEN, "needs_attention").await;
    verify_settings_flow(&h).await;

    let (st, disc) = h
        .owner_command(
            "integration_disconnect",
            None,
            &json!({ "connection_id": conn_id, "expected_revision": 3 }),
        )
        .await;
    assert_eq!(st, 200, "disconnect failed: {disc}");
    assert_eq!(disc["data"]["connection"]["state"], "revoked");
    assert_eq!(disc["data"]["connection"]["has_credential"], false);

    assert_integration_events(
        &h,
        &[
            "integration_connection_created",
            "integration_connection_disconnected",
            "integration_connection_edited",
            "integration_settings_saved",
        ],
    )
    .await;
    h.teardown().await;
}

async fn stage_and_connect_owner(h: &TestHarness, token: &str, expected_state: &str) -> String {
    let before: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.commands")
        .fetch_one(&h.pool)
        .await
        .unwrap();
    let (st, cache, staged) = h
        .owner_stage(&json!({
            "provider_id": "github",
            "method_kind": "token",
            "secret_payload": token,
            "host": "api.github.com",
        }))
        .await;
    assert_eq!(st, 200);
    assert_eq!(cache, "no-store");
    let after: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.commands")
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert_eq!(
        before, after,
        "staging must never write to checklist.commands"
    );

    let handle = staged["data"]["credential_handle"].as_str().unwrap();
    let (st, connected) = h
        .owner_command(
            "integration_connect",
            None,
            &json!({
                "provider_id": "github",
                "setup_method": "token",
                "credential_handle": handle,
            }),
        )
        .await;
    assert_eq!(st, 200, "connect failed: {connected}");
    assert_eq!(connected["data"]["connection"]["state"], expected_state);
    if expected_state == "needs_attention" {
        assert_eq!(
            connected["data"]["connection"]["reason_code"],
            "installation_missing"
        );
    }
    connected["data"]["connection"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn verify_stale_and_valid_rotation(h: &TestHarness, conn_id: &str) {
    let (st, _, staged_rot) = h
        .owner_stage(&json!({
            "provider_id": "github",
            "method_kind": "token",
            "secret_payload": ROTATED_GH_TOKEN,
            "host": "api.github.com",
        }))
        .await;
    assert_eq!(st, 200);
    let rot_handle = staged_rot["data"]["credential_handle"].as_str().unwrap();

    // Stale expected_revision returns 412 WITHOUT consuming the staged handle!
    let (st, stale) = h
        .owner_command(
            "integration_connection_edit",
            None,
            &json!({
                "connection_id": conn_id,
                "expected_revision": 99,
                "credential_handle": rot_handle,
            }),
        )
        .await;
    assert_eq!(st, 412);
    assert_eq!(stale["error"]["code"], "REVISION_CONFLICT");

    let (st, edited) = h
        .owner_command(
            "integration_connection_edit",
            None,
            &json!({
                "connection_id": conn_id,
                "expected_revision": 1,
                "credential_handle": rot_handle,
            }),
        )
        .await;
    assert_eq!(st, 200, "rotate failed: {edited}");
    assert_eq!(edited["data"]["connection"]["revision"], 2);
    assert_eq!(
        edited["data"]["connection"]["account_display"],
        "chris-gh-rotated"
    );

    let (st, val_only) = h
        .owner_command(
            "integration_connection_edit",
            None,
            &json!({ "connection_id": conn_id, "expected_revision": 2, "validate_only": true }),
        )
        .await;
    assert_eq!(st, 200, "validate_only failed: {val_only}");
    assert_eq!(val_only["data"]["connection"]["revision"], 3);
}

async fn verify_settings_flow(h: &TestHarness) {
    for bad in [-1.0, 0.0, 0.099, 720.1] {
        let (st, err) = h
            .owner_command(
                "integration_settings_save",
                None,
                &json!({ "integration_check_interval_hours": bad, "expected_revision": 1 }),
            )
            .await;
        assert_eq!(st, 400);
        assert_eq!(err["error"]["code"], "INTEGRATION_CHECK_INTERVAL_INVALID");
    }
    let (st, saved) = h
        .owner_command(
            "integration_settings_save",
            None,
            &json!({ "integration_check_interval_hours": 0.1, "expected_revision": 1 }),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(saved["data"]["integration_check_interval_hours"], 0.1);
    assert_eq!(saved["data"]["settings_revision"], 2);

    let (st, off) = h
        .owner_command(
            "integration_settings_save",
            None,
            &json!({ "integration_check_interval_hours": null, "expected_revision": 2 }),
        )
        .await;
    assert_eq!(st, 200);
    assert!(off["data"]["integration_check_interval_hours"].is_null());
    assert_eq!(off["data"]["settings_revision"], 3);
}

async fn assert_integration_events(h: &TestHarness, expected: &[&str]) {
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT kind FROM checklist.events WHERE entity_kind = 'integration' ORDER BY kind",
    )
    .fetch_all(&h.pool)
    .await
    .unwrap();
    for kind in expected {
        assert!(
            kinds.iter().any(|k| k == kind),
            "missing event {kind}: {kinds:?}"
        );
    }
}

#[checklist_test_pg::integration_test]
async fn pre_admission_command_refusals_emit_command_id_rejected_outcome_and_error_details() {
    let h = TestHarness::open().await;

    let (cid, st, expired) = owner_connect_vault(&h, "CHECKLIST_GITHUB_EXPIRED").await;
    assert_rejected_envelope(
        &expired,
        &cid,
        st,
        422,
        "INTEGRATION_CREDENTIAL_VALIDATION_FAILED",
    );
    assert_eq!(
        expired["error"]["details"]["reason_code"],
        "credential_expired"
    );

    let (cid, st, perms) = owner_connect_vault(&h, "CHECKLIST_GITHUB_MISSING_PERM").await;
    assert_rejected_envelope(
        &perms,
        &cid,
        st,
        422,
        "INTEGRATION_CREDENTIAL_VALIDATION_FAILED",
    );
    assert_eq!(
        perms["error"]["details"]["reason_code"],
        "permission_missing"
    );
    assert_eq!(
        perms["error"]["details"]["missing_permissions"],
        json!(["issues:write"])
    );

    let minted = h
        .service
        .identity
        .mint(&h.owner_token, Audience::Owner)
        .await
        .unwrap();
    let bad_cid = minted.command_id.to_string();
    let (st, bad_iv) = h
        .owner_command_with_id(
            "integration_settings_save",
            None,
            minted.command_id.as_uuid(),
            Some(minted.proof()),
            &json!({ "integration_check_interval_hours": 0, "expected_revision": 1 }),
        )
        .await;
    assert_rejected_envelope(
        &bad_iv,
        &bad_cid,
        st,
        400,
        "INTEGRATION_CHECK_INTERVAL_INVALID",
    );

    h.shutdown_edge();
    tokio::time::sleep(Duration::from_millis(50)).await;
    let (cid, st, edge_down) = owner_connect_vault(&h, "CHECKLIST_GITHUB_PAT").await;
    assert_rejected_envelope(&edge_down, &cid, st, 503, "INTEGRATION_EDGE_UNAVAILABLE");

    assert_uncertain_store_error_uses_unknown_outcome(&cid).await;
    h.teardown().await;
}

async fn owner_connect_vault(h: &TestHarness, vault: &str) -> (String, u16, Value) {
    let minted = h
        .service
        .identity
        .mint(&h.owner_token, Audience::Owner)
        .await
        .unwrap();
    let cid = minted.command_id.to_string();
    let (st, body) = h
        .owner_command_with_id(
            "integration_connect",
            None,
            minted.command_id.as_uuid(),
            Some(minted.proof()),
            &json!({
                "provider_id": "github",
                "setup_method": "vault_reference",
                "vault_secret_name": vault,
            }),
        )
        .await;
    (cid, st, body)
}

fn assert_rejected_envelope(body: &Value, cid: &str, st: u16, want_st: u16, want_code: &str) {
    assert_eq!(st, want_st, "unexpected status for {want_code}: {body}");
    assert_eq!(body["command_id"], cid, "missing command_id: {body}");
    assert_eq!(body["command_outcome"], "rejected", "wrong outcome: {body}");
    assert_eq!(body["error"]["code"], want_code, "wrong error code: {body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| !m.is_empty()),
        "missing error.message: {body}"
    );
    assert!(
        body["error"]["details"].is_object(),
        "missing details: {body}"
    );
}

async fn assert_uncertain_store_error_uses_unknown_outcome(cid: &str) {
    let resp = ApiError::from(StoreError::Database(None)).into_command_response_with(
        Some(cid),
        None,
        None,
    );
    assert_eq!(resp.status().as_u16(), 503);
    let raw = to_bytes(resp.into_body(), 16 * 1024).await.unwrap();
    let body: Value = serde_json::from_slice(&raw).unwrap();
    assert_eq!(body["command_id"], cid);
    assert_eq!(body["command_outcome"], "unknown");
    assert_eq!(body["error"]["code"], "STORE_UNAVAILABLE");
}
