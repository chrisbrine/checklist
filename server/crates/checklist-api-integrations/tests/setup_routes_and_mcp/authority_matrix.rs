//! Authority matrix: `agent_rule_changes`, orchestrator gate, owner-only resume,
//! browser `403` refusal on every route, and check-start observer join-in-flight (§7.2–§7.5).

use checklist_api_integrations::http::{
    INTEGRATION_COMMAND_ROUTES, INTEGRATION_QUERY_ROUTES, ROUTE_APP_FLOW_START,
    ROUTE_STAGE_CREDENTIAL,
};
use serde_json::{Value, json};

use super::fixture::TestHarness;
use super::fixture_edge::VALID_GH_TOKEN;

#[tokio::test]
async fn non_orchestrator_agent_refused_on_installation_wide_ops_while_orchestrator_allowed() {
    let h = TestHarness::open().await;

    let (st, stage_err) = h
        .http_post_bearer(
            ROUTE_STAGE_CREDENTIAL,
            &h.agent_a_token,
            &json!({ "provider_id": "github", "method_kind": "token", "secret_payload": VALID_GH_TOKEN }),
        )
        .await;
    assert_eq!(st, 403);
    assert_eq!(
        stage_err["error"]["code"],
        "INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED"
    );

    assert_orch_required(
        &h,
        &[
            (
                "integration_connect",
                json!({ "provider_id": "github", "setup_method": "vault_reference", "vault_secret_name": "CHECKLIST_GITHUB_PAT" }),
            ),
            (
                "integration_settings_save",
                json!({ "integration_check_interval_hours": 48, "expected_revision": 1 }),
            ),
            ("integration_check_start", json!({ "scope": "global" })),
        ],
    )
    .await;

    let conn_id = h.connect_github_vault().await;
    assert_orch_required(
        &h,
        &[
            (
                "integration_connection_edit",
                json!({ "connection_id": conn_id, "expected_revision": 1, "account_display": "x" }),
            ),
            (
                "integration_disconnect",
                json!({ "connection_id": conn_id, "expected_revision": 1 }),
            ),
        ],
    )
    .await;

    h.teardown().await;
}

async fn assert_orch_required(h: &TestHarness, calls: &[(&str, Value)]) {
    for (tool, args) in calls {
        let err = h
            .call_mcp(&h.agent_a_token, tool, args.clone(), None, None)
            .await
            .unwrap_err();
        assert_eq!(err.status.as_u16(), 403, "{tool}");
        assert_eq!(
            err.code, "INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED",
            "{tool}"
        );
    }
}

#[tokio::test]
async fn agent_rule_changes_gates_project_link_setup_and_preview() {
    let h = TestHarness::open().await;
    let conn_id = h.connect_github_vault().await;

    h.set_project_rule_changes("proj-a", "owner_only").await;
    let preview_err = h
        .call_mcp(
            &h.agent_a_token,
            "integration_link_preview",
            json!({ "project_id": "proj-a", "connection_id": conn_id, "external_scope": "acme/checklist" }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(preview_err.status.as_u16(), 403);
    assert_eq!(preview_err.code, "HUMAN_CHANNEL_REQUIRED");

    let (st, create_err) = h.create_github_link(&h.agent_a_token, &conn_id).await;
    assert_eq!(st, 403);
    assert_eq!(create_err["error"]["code"], "HUMAN_CHANNEL_REQUIRED");

    h.set_project_rule_changes("proj-a", "allowed").await;
    let (st, created) = h.create_github_link(&h.agent_a_token, &conn_id).await;
    assert_eq!(st, 200);
    let link_id = created["data"]["link"]["id"].as_str().unwrap().to_owned();

    h.set_project_rule_changes("proj-a", "owner_only").await;
    for (tool, args) in [
        (
            "integration_link_edit",
            json!({ "project_id": "proj-a", "link_id": link_id, "expected_revision": 1, "per_run_cap": 15 }),
        ),
        (
            "integration_link_remove",
            json!({ "project_id": "proj-a", "link_id": link_id, "expected_revision": 1 }),
        ),
    ] {
        let (st, body) = h
            .call_mcp(&h.agent_a_token, tool, args, None, None)
            .await
            .unwrap();
        assert_eq!(st.as_u16(), 403, "{tool}");
        assert_eq!(body["error"]["code"], "HUMAN_CHANNEL_REQUIRED", "{tool}");
    }
    h.teardown().await;
}

#[tokio::test]
async fn integration_links_resume_is_owner_only_and_resumes_paused_restore_links() {
    let h = TestHarness::open().await;
    let conn_id = h.connect_github_vault().await;
    let (st, link) = h.create_github_link(&h.orch_token, &conn_id).await;
    assert_eq!(st, 200);
    let link_id = link["data"]["link"]["id"].as_str().unwrap().to_owned();

    let paused = h
        .service
        .store
        .integrations()
        .pause_all_links_after_restore()
        .await
        .unwrap();
    assert_eq!(paused.paused_links, 1);

    let mcp_err = h
        .call_mcp(
            &h.orch_token,
            "integration_links_resume",
            json!({ "confirm_no_competing_instance": true }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(mcp_err.status.as_u16(), 404);

    let (st, orch_err) = h
        .http_post_bearer(
            "/v1/commands/integration_links_resume",
            &h.orch_token,
            &json!({ "command_id": uuid::Uuid::new_v4().to_string(), "confirm_no_competing_instance": true }),
        )
        .await;
    assert_eq!(st, 403);
    assert_eq!(orch_err["error"]["code"], "HUMAN_CHANNEL_REQUIRED");

    let (st, resumed) = h
        .owner_command(
            "integration_links_resume",
            None,
            &json!({ "confirm_no_competing_instance": true, "link_id": link_id }),
        )
        .await;
    assert_eq!(st, 200, "owner resume failed: {resumed}");
    assert_eq!(resumed["data"]["resumed_count"], 1);
    assert_eq!(resumed["data"]["links"][0]["state"], "active");
    h.teardown().await;
}

#[tokio::test]
async fn browser_token_refused_403_on_every_setup_check_and_credential_route() {
    let h = TestHarness::open().await;

    for path in INTEGRATION_QUERY_ROUTES {
        let (st, body) = h.http_get(path, &h.browser_token).await;
        assert_browser_forbidden(st, &body, path);
    }
    let post_routes = [ROUTE_STAGE_CREDENTIAL, ROUTE_APP_FLOW_START]
        .into_iter()
        .chain(INTEGRATION_COMMAND_ROUTES.iter().copied());
    for path in post_routes {
        let (st, body) = h.http_post_bearer(path, &h.browser_token, &json!({})).await;
        assert_browser_forbidden(st, &body, path);
    }
    let mcp_err = h
        .call_mcp(&h.browser_token, "integration_list", json!({}), None, None)
        .await
        .unwrap_err();
    assert_eq!(mcp_err.status.as_u16(), 403);
    h.teardown().await;
}

fn assert_browser_forbidden(st: u16, body: &serde_json::Value, path: &str) {
    assert_eq!(st, 403, "{path}");
    assert_eq!(
        body["error"]["details"]["reason"],
        "browser_route_forbidden"
    );
}

#[tokio::test]
async fn check_start_admits_caller_scoped_observer_and_joins_active_run() {
    let h = TestHarness::open().await;

    let (st1, r1) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_check_start",
            json!({ "scope": "project", "project_id": "proj-a" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st1.as_u16(), 202);
    assert_eq!(r1["data"]["joined"], false);
    let op1 = r1["operation_id"].as_str().unwrap().to_owned();
    let run1 = r1["data"]["run_id"].as_str().unwrap().to_owned();

    let (st2, r2) = h
        .call_mcp(
            &h.orch_token,
            "integration_check_start",
            json!({ "scope": "project", "project_id": "proj-a" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st2.as_u16(), 202);
    assert_eq!(r2["data"]["joined"], true);
    assert_eq!(r2["data"]["run_id"], run1);
    assert_ne!(r2["operation_id"].as_str().unwrap(), op1);

    let (st, status) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_status",
            json!({ "project_id": "proj-a" }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(status["data"]["active_run"]["id"], run1);
    assert_eq!(status["data"]["interval_hours"], 48);
    h.teardown().await;
}
