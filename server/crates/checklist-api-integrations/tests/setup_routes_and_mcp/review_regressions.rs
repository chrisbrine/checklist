//! Regression tests for `ProjectResponse` ingress framing, disabled/unknown app-flow refusals,
//! non-orchestrator `integration_status` run-total scoping, and gateway-valid browser cursors.

use std::sync::Arc;

use axum::Json;
use axum::http::{Extensions, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use checklist_api_integrations::app_flow::APP_FLOW_START_METHOD;
use checklist_api_integrations::browser::{BrowserIntegrationsQuery, browser_integrations_read};
use checklist_api_integrations::error::ApiError;
use checklist_api_integrations::http::{ROUTE_APP_FLOW_START, ROUTE_STAGE_CREDENTIAL};
use checklist_api_integrations::staging::STAGE_CREDENTIAL_METHOD;
use checklist_domain::identity::Audience;
use checklist_domain::protocol::cursor_valid;
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_github::github_manifest;
use serde_json::{Value, json};
use uuid::Uuid;

use super::client_alignment::record_two_project_global_run;
use super::fixture::TestHarness;
use super::fixture_edge::{VALID_GH_TOKEN, spawn_api_router};

fn marker_respond(_ext: &Extensions, body: &Value) -> Response {
    let mut resp = (StatusCode::OK, Json(body.clone())).into_response();
    resp.headers_mut()
        .insert("x-budgeted-output", HeaderValue::from_static("1"));
    resp
}

fn too_large_respond(_ext: &Extensions, _body: &Value) -> Response {
    StatusCode::PAYLOAD_TOO_LARGE.into_response()
}

#[checklist_test_pg::integration_test]
async fn project_response_encodes_every_integration_route_and_preserves_budget_refusals() {
    let h = TestHarness::open().await;
    let svc = h.service.clone().with_respond(marker_respond);
    let (base, task) = spawn_api_router(svc.router()).await;

    verify_query_and_ephemeral_respond(&h, &base).await;
    verify_command_and_browser_respond(&h, &base).await;
    verify_disabled_provider_app_flow(&h).await;

    task.abort();
    h.teardown().await;
}

async fn verify_query_and_ephemeral_respond(h: &TestHarness, base: &str) {
    let get_resp = h
        .http
        .get(format!("{base}/v1/queries/integration_providers"))
        .bearer_auth(&h.orch_token)
        .send()
        .await
        .unwrap();
    assert_eq!(get_resp.status(), 200);
    assert_eq!(get_resp.headers()["x-budgeted-output"], "1");
    assert_eq!(get_resp.headers()["cache-control"], "no-store");

    let stage_ok = post_signed(
        h,
        &format!("{base}{ROUTE_STAGE_CREDENTIAL}"),
        STAGE_CREDENTIAL_METHOD,
        None,
        &json!({
            "provider_id": "github",
            "method_kind": "token",
            "secret_payload": VALID_GH_TOKEN,
            "host": "api.github.com",
        }),
    )
    .await;
    assert_eq!(stage_ok.status(), 200);
    assert_eq!(stage_ok.headers()["x-budgeted-output"], "1");
    assert_eq!(stage_ok.headers()["cache-control"], "no-store");

    let app_unknown = post_signed(
        h,
        &format!("{base}{ROUTE_APP_FLOW_START}"),
        APP_FLOW_START_METHOD,
        None,
        &json!({ "provider_id": "linear", "redirect_url": "http://127.0.0.1:41234/cb" }),
    )
    .await;
    assert_eq!(app_unknown.status(), 400);
    assert_eq!(app_unknown.headers()["x-budgeted-output"], "1");
    let body = decode_json(app_unknown).await;
    assert_eq!(body["error"]["code"], "INTEGRATION_PROVIDER_UNKNOWN");
}

async fn verify_command_and_browser_respond(h: &TestHarness, base: &str) {
    let minted = h
        .service
        .identity
        .mint(&h.owner_token, Audience::Owner)
        .await
        .unwrap();
    let cmd_ok = post_signed(
        h,
        &format!("{base}/v1/commands/integration_settings_save"),
        "integration_settings_save",
        Some((minted.command_id.as_uuid(), minted.proof())),
        &json!({ "integration_check_interval_hours": 72, "expected_revision": 1 }),
    )
    .await;
    assert_eq!(cmd_ok.status(), 200);
    assert_eq!(cmd_ok.headers()["x-budgeted-output"], "1");

    let bad_id = Uuid::new_v4();
    let cmd_err = post_signed(
        h,
        &format!("{base}/v1/commands/integration_settings_save"),
        "integration_settings_save",
        Some((bad_id, "unused")),
        &json!({ "integration_check_interval_hours": 0.01, "expected_revision": 2 }),
    )
    .await;
    assert_eq!(cmd_err.status(), 400);
    assert_eq!(cmd_err.headers()["x-budgeted-output"], "1");
    let err_body = decode_json(cmd_err).await;
    assert_eq!(err_body["command_id"], bad_id.to_string());
    assert_eq!(err_body["command_outcome"], "rejected");
    assert_eq!(
        err_body["error"]["code"],
        "INTEGRATION_CHECK_INTERVAL_INVALID"
    );

    let ext = Extensions::new();
    let browser_err =
        ApiError::browser_forbidden().into_http_response_with(Some(marker_respond), Some(&ext));
    assert_eq!(browser_err.status(), StatusCode::FORBIDDEN);
    assert_eq!(browser_err.headers()["x-budgeted-output"], "1");

    let too_big =
        ApiError::browser_forbidden().into_http_response_with(Some(too_large_respond), Some(&ext));
    assert_eq!(too_big.status(), StatusCode::PAYLOAD_TOO_LARGE);
}

async fn verify_disabled_provider_app_flow(h: &TestHarness) {
    let mut gh = github_manifest();
    gh.enabled = false;
    let reg = Arc::new(
        IntegrationProviderRegistry::builder()
            .register_manifest(gh)
            .unwrap()
            .build(),
    );
    let mut svc = h.service.clone().with_respond(marker_respond);
    svc.registry = reg;
    let (base, task) = spawn_api_router(svc.router()).await;
    let resp = post_signed(
        h,
        &format!("{base}{ROUTE_APP_FLOW_START}"),
        APP_FLOW_START_METHOD,
        None,
        &json!({ "provider_id": "github", "redirect_url": "http://127.0.0.1:41234/cb" }),
    )
    .await;
    assert_eq!(resp.status(), 409);
    assert_eq!(resp.headers()["x-budgeted-output"], "1");
    let body = decode_json(resp).await;
    assert_eq!(body["error"]["code"], "INTEGRATION_PROVIDER_DISABLED");
    task.abort();
}

async fn decode_json(resp: reqwest::Response) -> Value {
    serde_json::from_slice(&resp.bytes().await.unwrap()).unwrap()
}

async fn post_signed(
    h: &TestHarness,
    url: &str,
    method: &str,
    admitted: Option<(Uuid, &str)>,
    payload: &Value,
) -> reqwest::Response {
    let (cmd_id, adm) = admitted.map_or_else(|| (Uuid::new_v4(), None), |(i, a)| (i, Some(a)));
    let headers = h
        .owner_signed_headers(method, None, cmd_id, adm, payload)
        .await;
    h.http
        .post(url)
        .headers(headers)
        .body(serde_json::to_vec(payload).unwrap())
        .send()
        .await
        .unwrap()
}

#[checklist_test_pg::integration_test]
async fn non_orchestrator_status_scopes_run_totals_and_browser_cursor_is_gateway_valid() {
    let h = TestHarness::open().await;
    let conn_id = h.connect_github_vault().await;
    let (st, la) = h.create_github_link(&h.orch_token, &conn_id).await;
    assert_eq!(st, 200);
    let link_a = la["data"]["link"]["id"].as_str().unwrap().to_owned();
    let (st, lb) = h
        .owner_command(
            "integration_link_create",
            Some("proj-b"),
            &json!({ "connection_id": conn_id, "external_scope": "acme/public-site" }),
        )
        .await;
    assert_eq!(st, 200);
    let link_b = lb["data"]["link"]["id"].as_str().unwrap().to_owned();

    record_two_project_global_run(&h, &link_a, &link_b).await;
    verify_scoped_status_totals(&h).await;
    verify_gateway_valid_browser_cursor(&h).await;

    h.teardown().await;
}

async fn verify_scoped_status_totals(h: &TestHarness) {
    let (st, agent_status) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_status",
            json!({}),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(agent_status["data"]["last_run"]["links_total"], 1);
    assert_eq!(agent_status["data"]["last_run"]["links_done"], 1);
    assert_eq!(agent_status["data"]["last_run"]["counts"]["new"], 3);

    let (st, orch_status) = h
        .call_mcp(&h.orch_token, "integration_status", json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(orch_status["data"]["last_run"]["links_total"], 2);
    assert_eq!(orch_status["data"]["last_run"]["links_done"], 2);
    assert_eq!(orch_status["data"]["last_run"]["counts"]["new"], 10);
}

async fn verify_gateway_valid_browser_cursor(h: &TestHarness) {
    let binding = json!({ "reader": "br-page" });
    let readable = vec!["proj-a".to_owned(), "proj-b".to_owned()];
    let p1 = browser_integrations_read(
        &h.service,
        &readable,
        &BrowserIntegrationsQuery {
            limit: Some(1),
            cursor: None,
        },
        &binding,
    )
    .await
    .unwrap();
    assert!(p1.body.has_more);
    let cursor = p1.body.next_cursor.clone().expect("next_cursor");
    assert!(
        cursor_valid(&cursor),
        "cursor `{cursor}` must pass gateway cursor_valid"
    );
    let p2 = browser_integrations_read(
        &h.service,
        &readable,
        &BrowserIntegrationsQuery {
            limit: Some(1),
            cursor: Some(cursor),
        },
        &binding,
    )
    .await
    .unwrap();
    assert!(!p2.body.has_more);
    assert_eq!(p2.body.links.len(), 1);
    assert_ne!(p1.body.links[0].id, p2.body.links[0].id);
}

#[checklist_test_pg::integration_test]
async fn status_and_browser_honor_failed_automatic_cooldown_at_six_minutes() {
    use super::client_alignment::start_scheduled_run;
    use time::format_description::well_known::Rfc3339;

    let h = TestHarness::open().await;
    let connection = h.connect_github_vault().await;
    assert_eq!(
        h.create_github_link(&h.orch_token, &connection).await.0,
        200
    );
    let store = h.service.store.integrations();
    store
        .save_installation_settings(Some(0.1), 1)
        .await
        .unwrap();
    let id = &start_scheduled_run(&h).await;
    store.mark_check_run_running(id, 1).await.unwrap();
    let (failed, _) = store
        .finish_check_run(id, false, Default::default(), &[])
        .await
        .unwrap();
    let retry = (failed.finished_at.unwrap() + time::Duration::hours(1))
        .format(&Rfc3339)
        .unwrap();
    let (code, status) = h
        .call_mcp(&h.orch_token, "integration_status", json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(code, 200);
    let browser = browser_integrations_read(
        &h.service,
        &["proj-a".to_owned()],
        &BrowserIntegrationsQuery::default(),
        &json!({"reader": "br-1"}),
    )
    .await
    .unwrap();
    h.teardown().await;
    assert_eq!(status["data"]["next_run_at"], retry);
    assert_eq!(browser.body.next_run_at.as_deref(), Some(retry.as_str()));
}
