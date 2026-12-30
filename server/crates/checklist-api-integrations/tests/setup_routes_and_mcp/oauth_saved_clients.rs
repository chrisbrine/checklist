//! End-to-end HTTP + PG 19 + bridge tests for persistent OAuth public client IDs (`CL-1041`).

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{Json, Router, routing::post};
use checklist_integration_core::{CredentialKind, ValidatedAccount};
use checklist_integration_edge::{
    BridgeSecret, ConsumeHandleRequest, ConsumeHandleResponse, EdgeClientConfig,
    EdgeExecuteRequest, EdgeExecuteResponse, EdgeOperationResult, IntegrationEdgeClient,
    ROUTE_CONSUME_HANDLE, ROUTE_EXECUTE, ROUTE_STAGE_CREDENTIAL, StageCredentialRequest,
    StageCredentialResponse, encode_ciphertext_b64, protocol::OAuthProgress,
};
use serde_json::{Value, json};
use time::OffsetDateTime;
use tokio::net::TcpListener;

use super::fixture::TestHarness;

#[derive(Default)]
struct RecordedBridge {
    stages: Mutex<Vec<StageCredentialRequest>>,
    next_client_id: Mutex<String>,
}

async fn handle_mock_stage(
    rec: Arc<RecordedBridge>,
    req: StageCredentialRequest,
) -> Json<StageCredentialResponse> {
    let has_client = req.saved_oauth_client_id.is_some()
        || req.saved_oauth_ciphertext.is_some()
        || req.secret_payload.starts_with("start:");
    let is_poll = req.secret_payload == "poll-1";
    rec.stages.lock().unwrap().push(req);
    let expires_at = OffsetDateTime::now_utc() + time::Duration::minutes(5);
    if is_poll {
        return Json(StageCredentialResponse {
            oauth: None,
            editable_client_id: None,
            credential_handle: "ih_oauth_1041".into(),
            expires_at,
            host: "api.github.com".into(),
            account_display: None,
            install_url: None,
        });
    }
    let oauth = if has_client {
        OAuthProgress::Pending {
            poll_handle: "poll-1".into(),
            user_code: "ABCD-EFGH".into(),
            interval: 5,
        }
    } else {
        OAuthProgress::Unavailable
    };
    Json(StageCredentialResponse {
        oauth: Some(oauth),
        editable_client_id: None,
        credential_handle: String::new(),
        expires_at,
        host: "api.github.com".into(),
        account_display: None,
        install_url: None,
    })
}

async fn handle_mock_consume(
    rec: Arc<RecordedBridge>,
    _req: ConsumeHandleRequest,
) -> Json<ConsumeHandleResponse> {
    let cid = rec.next_client_id.lock().unwrap().clone();
    Json(ConsumeHandleResponse {
        credential_ciphertext_b64: encode_ciphertext_b64(b"CT-OAUTH-1041"),
        credential_key_version: 1,
        credential_kind: CredentialKind::OauthToken,
        expires_at: None,
        host: "api.github.com".into(),
        account_hint: None,
        oauth_client_id: Some(cid),
    })
}

async fn handle_mock_execute(req: EdgeExecuteRequest) -> Json<EdgeExecuteResponse> {
    Json(EdgeExecuteResponse {
        correlation_id: req.correlation_id,
        provider_id: req.provider_id,
        result: EdgeOperationResult::ValidateCredential(ValidatedAccount {
            account_display: "@chrisbrine".into(),
            host: "api.github.com".into(),
            resolved_api_host: None,
            granted_scopes: vec!["repo".into(), "read:org".into()],
            missing_permissions: Vec::new(),
            permission_summary: "GitHub OAuth".into(),
            expires_at: None,
        }),
    })
}

async fn spawn_recording_edge() -> (Arc<IntegrationEdgeClient>, Arc<RecordedBridge>) {
    let rec = Arc::new(RecordedBridge {
        stages: Mutex::new(Vec::new()),
        next_client_id: Mutex::new("Ov23liFirstApp01".into()),
    });
    let (s_rec, c_rec) = (Arc::clone(&rec), Arc::clone(&rec));
    let router = Router::new()
        .route(
            ROUTE_STAGE_CREDENTIAL,
            post(move |Json(req)| handle_mock_stage(Arc::clone(&s_rec), req)),
        )
        .route(
            ROUTE_CONSUME_HANDLE,
            post(move |Json(req)| handle_mock_consume(Arc::clone(&c_rec), req)),
        )
        .route(ROUTE_EXECUTE, post(|Json(req)| handle_mock_execute(req)));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let secret = BridgeSecret::from_bytes(b"cl1041-bridge-secret-32-bytes-ok".to_vec()).unwrap();
    let mut cfg = EdgeClientConfig::new(format!("http://127.0.0.1:{}", addr.port()), secret);
    cfg.connect_timeout = Duration::from_secs(5);
    cfg.request_timeout = Duration::from_secs(15);
    (Arc::new(IntegrationEdgeClient::new(cfg).unwrap()), rec)
}

#[checklist_test_pg::integration_test]
async fn cl1041_oauth_client_id_persists_through_connect_edit_disconnect_and_ciphertext_fallback() {
    let (edge_client, rec) = spawn_recording_edge().await;
    let h = TestHarness::open_with_edge(Some(edge_client)).await;
    let store = h.service.store.integrations();

    let (st0, _, body0) = h
        .owner_stage(
            &json!({"provider_id":"github","method_kind":"oauth_start","secret_payload":"start"}),
        )
        .await;
    assert_eq!(st0, 200);
    assert_eq!(body0["data"]["oauth"]["status"], "unavailable");
    assert_eq!(store.get_oauth_client_id("github").await.unwrap(), None);

    let (st_start, _, _) = h
        .owner_stage(&json!({"provider_id":"github","method_kind":"oauth_start","secret_payload":"start:Ov23liFirstApp01"}))
        .await;
    assert_eq!(st_start, 200);
    assert_eq!(store.get_oauth_client_id("github").await.unwrap(), None);

    let (_, _, poll_body) = h
        .owner_stage(
            &json!({"provider_id":"github","method_kind":"oauth_poll","secret_payload":"poll-1"}),
        )
        .await;
    let handle = poll_body["data"]["credential_handle"].as_str().unwrap();
    let (st_conn, conn_body) = h
        .owner_command(
            "integration_connect",
            None,
            &json!({"provider_id":"github","setup_method":"token","credential_handle":handle}),
        )
        .await;
    assert_eq!(st_conn, 200, "connect failed: {conn_body}");
    let conn_id = conn_body["data"]["connection"]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        store
            .get_oauth_client_id("github")
            .await
            .unwrap()
            .as_deref(),
        Some("Ov23liFirstApp01")
    );

    assert_saved_client_and_edit(&h, &rec, &conn_id).await;
    assert_ciphertext_fallback_and_disconnect(&h, &rec, &conn_id).await;
    h.teardown().await;
}

async fn assert_saved_client_and_edit(h: &TestHarness, rec: &Arc<RecordedBridge>, conn_id: &str) {
    let store = h.service.store.integrations();
    let (st_re, _, body_re) = h
        .owner_stage(&json!({
            "provider_id":"github","method_kind":"oauth_start",
            "secret_payload":"start","connection_id":conn_id
        }))
        .await;
    assert_eq!(st_re, 200);
    assert_eq!(body_re["data"]["oauth"]["status"], "pending");
    assert_eq!(
        rec.stages
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .saved_oauth_client_id
            .as_deref(),
        Some("Ov23liFirstApp01")
    );

    *rec.next_client_id.lock().unwrap() = "Ov23liSecondApp2".into();
    let (_, _, poll2) = h
        .owner_stage(
            &json!({"provider_id":"github","method_kind":"oauth_poll","secret_payload":"poll-1"}),
        )
        .await;
    let h2 = poll2["data"]["credential_handle"].as_str().unwrap();
    let (st_ed, ed_body): (u16, Value) = h
        .owner_command(
            "integration_connection_edit",
            None,
            &json!({"connection_id":conn_id,"expected_revision":1,"credential_handle":h2}),
        )
        .await;
    assert_eq!(st_ed, 200, "edit failed: {ed_body}");
    assert_eq!(
        store
            .get_oauth_client_id("github")
            .await
            .unwrap()
            .as_deref(),
        Some("Ov23liSecondApp2")
    );
}

async fn assert_ciphertext_fallback_and_disconnect(
    h: &TestHarness,
    rec: &Arc<RecordedBridge>,
    conn_id: &str,
) {
    let store = h.service.store.integrations();
    sqlx::query("DELETE FROM checklist.integration_oauth_clients WHERE provider_id = 'github'")
        .execute(&h.pool)
        .await
        .unwrap();
    let (st_fb, _, body_fb) = h
        .owner_stage(&json!({
            "provider_id":"github","method_kind":"oauth_start",
            "secret_payload":"start","connection_id":conn_id
        }))
        .await;
    assert_eq!(st_fb, 200);
    assert_eq!(body_fb["data"]["oauth"]["status"], "pending");
    let fb_req = rec.stages.lock().unwrap().last().unwrap().clone();
    assert!(fb_req.saved_oauth_client_id.is_none());
    assert_eq!(
        fb_req
            .saved_oauth_ciphertext
            .as_ref()
            .map(|c| c.connection_id.as_str()),
        Some(conn_id)
    );

    store
        .upsert_oauth_client_id("github", "Ov23liSecondApp2", "owner:chris")
        .await
        .unwrap();
    let (st_disc, _) = h
        .owner_command(
            "integration_disconnect",
            None,
            &json!({"connection_id":conn_id,"expected_revision":2}),
        )
        .await;
    assert_eq!(st_disc, 200);
    let (st_after, _, body_after) = h
        .owner_stage(
            &json!({"provider_id":"github","method_kind":"oauth_start","secret_payload":"start"}),
        )
        .await;
    assert_eq!(st_after, 200);
    assert_eq!(body_after["data"]["oauth"]["status"], "pending");
    assert_eq!(
        rec.stages
            .lock()
            .unwrap()
            .last()
            .unwrap()
            .saved_oauth_client_id
            .as_deref(),
        Some("Ov23liSecondApp2")
    );
}
