//! Client-alignment tests: `pending_action_count`/`install_url`, scope link annotations,
//! owner-only `POST /v1/integrations/app-flow/start`, and dedicated `browser_integrations_read`.

#[path = "organization_reads.rs"]
mod organization_reads;

use checklist_api_integrations::browser::{
    BrowserIntegrationsQuery, BrowserIntegrationsRead, browser_integrations_read,
};
use checklist_api_integrations::http::ROUTE_APP_FLOW_START;
use checklist_integration_core::IntegrationReasonCode;
use checklist_store_integrations::{
    CheckRunCounts, CheckRunLinkResult, CheckRunScopeKind, CheckRunTrigger, ConnectionState,
    StartCheckRunInput,
};
use serde_json::{Value, json};

use super::fixture::TestHarness;
use super::fixture_edge::INSTALL_MISSING_TOKEN;
use super::mcp_helper::seed_imported_ticket_and_action;

#[checklist_test_pg::integration_test]
async fn connection_summary_reports_pending_actions_install_url_and_scope_link_annotations() {
    let h = TestHarness::open().await;
    let conn_id = h.connect_github_vault().await;

    let (st, before) = h
        .call_mcp(
            &h.orch_token,
            "integration_scopes_list",
            json!({ "connection_id": conn_id }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert!(
        before["data"]["scopes"][0]
            .get("linked_project_id")
            .is_none()
    );

    let (st, created) = h.create_github_link(&h.orch_token, &conn_id).await;
    assert_eq!(st, 200);
    let link_id = created["data"]["link"]["id"].as_str().unwrap().to_owned();
    let _ = seed_imported_ticket_and_action(&h, &conn_id, &link_id, "901", "marker-align-1").await;

    let (st, after) = h
        .call_mcp(
            &h.orch_token,
            "integration_scopes_list",
            json!({
                "connection_id": conn_id,
                "git_remotes": [
                    "origin=git@github.com:acme/checklist.git",
                    "public=git@github.com:acme/public-site.git",
                ],
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(after["data"]["scopes"][0]["linked_project_id"], "proj-a");
    assert_eq!(after["data"]["scopes"][0]["linked_project_name"], "Alpha");
    assert_suggestion_visibility_and_links(&after["data"]["suggestions"]);

    let (st, listed) = h
        .call_mcp(&h.orch_token, "integration_list", json!({}), None, None)
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(listed["data"]["connections"][0]["pending_action_count"], 1);

    verify_install_url_on_missing_installation(&h).await;
    h.teardown().await;
}

fn assert_suggestion_visibility_and_links(suggestions: &Value) {
    let sugs = suggestions.as_array().unwrap();
    let linked_sug = sugs
        .iter()
        .find(|s| s["canonical_id"] == "acme/checklist")
        .expect("linked suggestion");
    assert_eq!(linked_sug["visibility"], "private");
    assert_eq!(linked_sug["linked_project_id"], "proj-a");
    assert_eq!(linked_sug["linked_project_name"], "Alpha");
    let public_sug = sugs
        .iter()
        .find(|s| s["canonical_id"] == "acme/public-site")
        .expect("public suggestion");
    assert_eq!(public_sug["visibility"], "public");
    assert!(public_sug.get("linked_project_id").is_none());
    assert!(public_sug.get("linked_project_name").is_none());
}

async fn verify_install_url_on_missing_installation(h: &TestHarness) {
    let (st, _, staged) = h
        .owner_stage(&json!({
            "provider_id": "github",
            "method_kind": "token",
            "secret_payload": INSTALL_MISSING_TOKEN,
            "host": "api.github.com",
        }))
        .await;
    assert_eq!(st, 200);
    let (st, conn) = h
        .owner_command(
            "integration_connect",
            None,
            &json!({
                "provider_id": "github",
                "setup_method": "token",
                "credential_handle": staged["data"]["credential_handle"],
                "account_display": "checklist-dev-app",
            }),
        )
        .await;
    assert_eq!(st, 200);
    assert_eq!(
        conn["data"]["connection"]["install_url"],
        "https://github.com/apps/checklist-dev-app/installations/new"
    );
}

#[checklist_test_pg::integration_test]
async fn app_flow_start_is_owner_only_and_builds_github_manifest() {
    let h = TestHarness::open().await;

    let (st, agent_err) = h
        .http_post_bearer(
            ROUTE_APP_FLOW_START,
            &h.orch_token,
            &json!({ "provider_id": "github", "redirect_url": "http://127.0.0.1:41234/cb", "state": "s1" }),
        )
        .await;
    assert_eq!(st, 403);
    assert_eq!(agent_err["error"]["code"], "HUMAN_CHANNEL_REQUIRED");

    let (st, _cache, bad_prov) = h
        .owner_app_flow_start(&json!({
            "provider_id": "sentry",
            "redirect_url": "http://127.0.0.1:41234/cb",
            "state": "s1",
        }))
        .await;
    assert_eq!(st, 400);
    assert_eq!(bad_prov["error"]["code"], "INVALID_INPUT");

    let (st, cache, ok) = h
        .owner_app_flow_start(&json!({
            "provider_id": "github",
            "redirect_url": "http://127.0.0.1:41234/cb",
            "state": "nonce-abc",
        }))
        .await;
    assert_eq!(st, 200, "app-flow start failed: {ok}");
    assert_eq!(cache, "no-store");
    assert_eq!(
        ok["data"]["manifest_url"],
        "https://github.com/settings/apps/new"
    );
    assert_eq!(ok["data"]["state"], "nonce-abc");
    let manifest: Value =
        serde_json::from_str(ok["data"]["manifest_json"].as_str().unwrap()).unwrap();
    assert_eq!(manifest["url"], "https://github.com/apps");
    assert_eq!(manifest["redirect_url"], "http://127.0.0.1:41234/cb");
    assert_eq!(manifest["default_permissions"]["issues"], "write");
    assert_eq!(manifest["default_permissions"]["metadata"], "read");
    assert_eq!(manifest["hook_attributes"]["active"], false);
    h.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn browser_projection_fails_closed_omits_secrets_and_scopes_run_counts() {
    let h = TestHarness::open().await;
    let binding = json!({ "reader": "br-1" });
    assert_browser_empty_fails_closed(&h, &binding).await;

    let (conn_a, link_a_id, link_b_id) = seed_two_project_browser_fixture(&h).await;
    record_two_project_global_run(&h, &link_a_id, &link_b_id).await;

    let read = browser_integrations_read(
        &h.service,
        &["proj-a".to_owned()],
        &BrowserIntegrationsQuery::default(),
        &binding,
    )
    .await
    .unwrap();
    assert_browser_read_invariants(&read);

    // Disconnecting keeps no_account link + Disconnected account visible and changes ETag.
    let (st, _) = h
        .owner_command(
            "integration_disconnect",
            None,
            &json!({ "connection_id": conn_a, "expected_revision": 2 }),
        )
        .await;
    assert_eq!(st, 200);
    let after = browser_integrations_read(
        &h.service,
        &["proj-a".to_owned()],
        &BrowserIntegrationsQuery::default(),
        &binding,
    )
    .await
    .unwrap();
    assert_eq!(after.body.accounts.len(), 1);
    assert_eq!(after.body.accounts[0].state, ConnectionState::Revoked);
    assert_ne!(read.etag, after.etag);
    h.teardown().await;
}

async fn assert_browser_empty_fails_closed(h: &TestHarness, binding: &serde_json::Value) {
    let empty = browser_integrations_read(
        &h.service,
        &[],
        &BrowserIntegrationsQuery::default(),
        binding,
    )
    .await
    .unwrap();
    assert_eq!(empty.cache_control, "no-store");
    assert_eq!(empty.body.schema_version, 1);
    assert!(empty.body.links.is_empty() && empty.body.accounts.is_empty());
}

async fn seed_two_project_browser_fixture(h: &TestHarness) -> (String, String, String) {
    let conn_a = h.connect_github_vault().await;
    let (st, link_a) =
        create_link_with_epic(h, &conn_a, "proj-a", "acme/checklist", "Bug Triage").await;
    assert_eq!(st, 200);
    let link_a_id = link_a["data"]["link"]["id"].as_str().unwrap().to_owned();
    let (st, link_b) = h
        .owner_command(
            "integration_link_create",
            Some("proj-b"),
            &json!({ "connection_id": conn_a, "external_scope": "acme/public-site" }),
        )
        .await;
    assert_eq!(st, 200);
    let link_b_id = link_b["data"]["link"]["id"].as_str().unwrap().to_owned();
    h.service
        .store
        .integrations()
        .set_connection_health(
            &conn_a,
            ConnectionState::NeedsAttention,
            Some(IntegrationReasonCode::VaultUnavailable),
            &[],
        )
        .await
        .unwrap();
    (conn_a, link_a_id, link_b_id)
}

fn assert_browser_read_invariants(read: &BrowserIntegrationsRead) {
    assert_eq!(read.body.schema_version, 1);
    assert_eq!(read.body.links.len(), 1);
    assert_eq!(
        read.body.links[0].scope_url.as_deref(),
        Some("https://github.com/acme/checklist")
    );
    assert_eq!(read.body.links[0].epic_name.as_deref(), Some("Bug Triage"));
    assert_eq!(read.body.accounts.len(), 1);
    assert_eq!(
        read.body.accounts[0].status_message.as_deref(),
        Some("The saved secret could not be read.")
    );

    let last_run = read.body.last_run.as_ref().expect("last_run");
    assert_eq!(last_run.links_total, 1);
    assert_eq!(last_run.links_done, 1);
    assert_eq!(last_run.counts.new, 3);

    let serialized = serde_json::to_string(&read.body).unwrap();
    for forbidden in [
        "vault_secret_name",
        "CHECKLIST_GITHUB_PAT",
        "credential_kind",
        "setup_method",
        "granted_scopes",
        "has_credential",
        "has_webhook_secret",
        "acme/public-site",
    ] {
        assert!(
            !serialized.contains(forbidden),
            "browser response leaked `{forbidden}`"
        );
    }
}

async fn create_link_with_epic(
    h: &TestHarness,
    conn_id: &str,
    project_id: &str,
    scope: &str,
    epic_name: &str,
) -> (u16, Value) {
    let epic_id = format!("epic-{}", uuid::Uuid::new_v4().simple());
    sqlx::query(
        "INSERT INTO checklist.epics(project_id, id, key, revision, name, archived, created_at, updated_at, details)
         VALUES ($1, $2, 'ALP-E1', 1, $3, false, clock_timestamp(), clock_timestamp(), '{}'::jsonb)",
    )
    .bind(project_id)
    .bind(&epic_id)
    .bind(epic_name)
    .execute(&h.pool)
    .await
    .unwrap();
    h.owner_command(
        "integration_link_create",
        Some(project_id),
        &json!({ "connection_id": conn_id, "external_scope": scope, "epic_mode": "existing", "epic_id": epic_id }),
    )
    .await
}

pub(super) async fn start_scheduled_run(h: &TestHarness) -> String {
    let store = h.service.store.integrations();
    let started = store
        .start_or_join_check_run(&StartCheckRunInput {
            scope_kind: CheckRunScopeKind::Global,
            project_id: None,
            trigger: CheckRunTrigger::Schedule,
            triggered_by: "service:integration-check".into(),
            observer_operation_id: None,
        })
        .await
        .unwrap();
    started.run.id
}

pub(crate) async fn record_two_project_global_run(
    h: &TestHarness,
    link_a_id: &str,
    link_b_id: &str,
) {
    let store = h.service.store.integrations();
    let id = start_scheduled_run(h).await;
    let results = vec![
        CheckRunLinkResult {
            link_id: link_a_id.into(),
            project_id: "proj-a".into(),
            provider_id: "github".into(),
            external_scope: "acme/checklist".into(),
            new: 3,
            skipped: 0,
            carried_over: 0,
            failed: 0,
            error_code: None,
        },
        CheckRunLinkResult {
            link_id: link_b_id.into(),
            project_id: "proj-b".into(),
            provider_id: "github".into(),
            external_scope: "acme/public-site".into(),
            new: 7,
            skipped: 1,
            carried_over: 0,
            failed: 0,
            error_code: None,
        },
    ];
    let counts = CheckRunCounts {
        new: 10,
        skipped: 1,
        carried_over: 0,
        failed: 0,
    };
    let _ = store.mark_check_run_running(&id, 2).await.unwrap();
    let _ = store
        .update_check_run_progress(&id, 2, None, counts, &results)
        .await
        .unwrap();
    let _ = store
        .finish_check_run(&id, true, counts, &results)
        .await
        .unwrap();
}
