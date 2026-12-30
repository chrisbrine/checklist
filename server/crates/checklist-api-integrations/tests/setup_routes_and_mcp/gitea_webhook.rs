//! Gitea webhook secret provisioning, rotation, disablement, and zero-plaintext persistence (`CL-754`).

use serde_json::json;

use super::fixture::TestHarness;

#[checklist_test_pg::integration_test]
async fn gitea_webhook_secret_provisions_rotates_disables_without_persisting_plaintext() {
    let h = TestHarness::open().await;
    let gh_conn = h.connect_github_vault().await;
    let gh_err = h
        .call_mcp(
            &h.agent_a_token,
            "integration_link_create",
            json!({
                "project_id": "proj-a",
                "connection_id": gh_conn,
                "external_scope": "acme/checklist",
                "enable_webhook": true,
            }),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(gh_err.code, "INTEGRATION_ACTION_UNSUPPORTED");

    let gitea_cid = connect_gitea_vault(&h).await;
    let (link_id, sec1) = provision_gitea_webhook_and_check_replay(&h, &gitea_cid).await;
    let sec2 = rotate_and_disable_gitea_webhook(&h, &link_id, &sec1).await;
    assert_no_plaintext_webhook_in_pg(&h, &[&sec1, &sec2]).await;
    h.teardown().await;
}

async fn connect_gitea_vault(h: &TestHarness) -> String {
    let (st, gitea_conn) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_connect",
            json!({
                "provider_id": "gitea",
                "setup_method": "vault_reference",
                "vault_secret_name": "CHECKLIST_GITEA_PAT",
                "host": "git.nalgrove.home.arpa",
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200, "gitea connect failed: {gitea_conn}");
    gitea_conn["data"]["connection"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn provision_gitea_webhook_and_check_replay(
    h: &TestHarness,
    gitea_cid: &str,
) -> (String, String) {
    let adm = h
        .service
        .identity
        .mint(
            &h.agent_a_token,
            checklist_domain::identity::Audience::Agent,
        )
        .await
        .unwrap();
    let create_args = json!({
        "project_id": "proj-a",
        "connection_id": gitea_cid,
        "external_scope": "chris/checklist",
        "enable_webhook": true,
    });
    let (st, created) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_link_create",
            create_args.clone(),
            Some(&adm.command_id.to_string()),
            Some(adm.proof()),
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200, "gitea link create failed: {created}");
    let link_id = created["data"]["link"]["id"].as_str().unwrap().to_owned();
    let sec1 = created["data"]["webhook_secret"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(sec1.starts_with("whsec_"));
    assert_eq!(
        created["data"]["webhook_path"].as_str(),
        Some(format!("/v1/integrations/webhooks/gitea/{link_id}").as_str())
    );
    assert_eq!(created["data"]["link"]["has_webhook_secret"], true);

    let (st, replayed) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_link_create",
            create_args,
            Some(&adm.command_id.to_string()),
            Some(adm.proof()),
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert!(replayed["data"].get("webhook_secret").is_none());
    (link_id, sec1)
}

async fn rotate_and_disable_gitea_webhook(h: &TestHarness, link_id: &str, sec1: &str) -> String {
    let (st, rotated) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_link_edit",
            json!({
                "project_id": "proj-a",
                "link_id": link_id,
                "expected_revision": 1,
                "rotate_webhook_secret": true,
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200, "rotate failed: {rotated}");
    let sec2 = rotated["data"]["webhook_secret"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(sec2.starts_with("whsec_") && sec2 != sec1);

    let (st, disabled) = h
        .call_mcp(
            &h.agent_a_token,
            "integration_link_edit",
            json!({
                "project_id": "proj-a",
                "link_id": link_id,
                "expected_revision": 2,
                "enable_webhook": false,
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert_eq!(disabled["data"]["link"]["has_webhook_secret"], false);
    assert!(disabled["data"].get("webhook_secret").is_none());
    sec2
}

async fn assert_no_plaintext_webhook_in_pg(h: &TestHarness, secrets: &[&str]) {
    for (tbl, col) in [
        ("commands", "result::text"),
        ("events", "payload::text"),
        (
            "integration_links",
            "encode(coalesce(webhook_secret_ciphertext, ''::bytea), 'escape')",
        ),
    ] {
        let sql = format!(
            "SELECT count(*)::bigint FROM checklist.{tbl} WHERE {col} LIKE $1 OR {col} LIKE $2"
        );
        let hits: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(format!("%{}%", secrets[0]))
            .bind(format!("%{}%", secrets[1]))
            .fetch_one(&h.pool)
            .await
            .unwrap();
        assert_eq!(
            hits, 0,
            "plaintext webhook secret leaked in checklist.{tbl}"
        );
    }
}

#[checklist_test_pg::integration_test]
async fn unauthorized_webhook_link_create_and_edit_refuse_before_edge_provision() {
    use std::sync::atomic::Ordering;

    let h = TestHarness::open().await;
    let gitea_cid = connect_gitea_vault(&h).await;
    let (link_id, _) = provision_gitea_webhook_and_check_replay(&h, &gitea_cid).await;
    let (svc, edge_calls, edge_task) = service_with_counting_edge(&h).await;

    h.set_project_rule_changes("proj-b", "allowed").await;
    let create = json!({ "connection_id": gitea_cid, "external_scope": "chris/other", "enable_webhook": true });
    let edit = json!({ "link_id": link_id, "expected_revision": 1, "rotate_webhook_secret": true });

    assert_zero_edge_refusals(
        &svc,
        &edge_calls,
        "agent.access.bad.token",
        "proj-a",
        (&create, &edit),
        (401, "UNAUTHENTICATED"),
    )
    .await;
    assert_zero_edge_refusals(
        &svc,
        &edge_calls,
        &h.agent_a_token,
        "proj-b",
        (&create, &edit),
        (403, "FORBIDDEN"),
    )
    .await;
    h.set_project_rule_changes("proj-a", "owner_only").await;
    assert_zero_edge_refusals(
        &svc,
        &edge_calls,
        &h.agent_a_token,
        "proj-a",
        (&create, &edit),
        (403, "HUMAN_CHANNEL_REQUIRED"),
    )
    .await;
    assert_eq!(edge_calls.load(Ordering::SeqCst), 0);

    edge_task.abort();
    h.teardown().await;
}

async fn assert_zero_edge_refusals(
    svc: &checklist_api_integrations::IntegrationApiService,
    edge_calls: &std::sync::atomic::AtomicUsize,
    token: &str,
    pid: &str,
    (create, edit): (&serde_json::Value, &serde_json::Value),
    (status, code): (u16, &str),
) {
    use checklist_api_integrations::commands::{CommandInput, dispatch_command_with_ephemeral};
    use checklist_store_runtime::identity::Mutation;
    use std::sync::atomic::Ordering;

    for (method, args) in [
        ("integration_link_create", create),
        ("integration_link_edit", edit),
    ] {
        let cid = uuid::Uuid::new_v4().to_string();
        let input = CommandInput {
            access: token,
            method,
            project_id: Some(pid),
            args,
            mutation: Mutation {
                command_id: &cid,
                admission: None,
                signature: None,
            },
        };
        let err = dispatch_command_with_ephemeral(svc, input)
            .await
            .unwrap_err();
        assert_eq!(err.status.as_u16(), status, "{method}/{pid}");
        assert_eq!(err.code, code, "{method}/{pid}");
        assert_eq!(
            edge_calls.load(Ordering::SeqCst),
            0,
            "edge hit on {method}/{pid}"
        );
    }
}

async fn service_with_counting_edge(
    h: &TestHarness,
) -> (
    checklist_api_integrations::IntegrationApiService,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    use axum::{Router, http::StatusCode, routing::any};
    use checklist_integration_edge::{BridgeSecret, EdgeClientConfig, IntegrationEdgeClient};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    let calls = Arc::new(AtomicUsize::new(0));
    let c = Arc::clone(&calls);
    let router = Router::new().fallback(any(move || {
        let c = Arc::clone(&c);
        async move {
            c.fetch_add(1, Ordering::SeqCst);
            StatusCode::INTERNAL_SERVER_ERROR
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    let bridge = BridgeSecret::from_bytes(b"cl751-bridge-secret-32-bytes-min!".to_vec()).unwrap();
    let cfg = EdgeClientConfig::new(format!("http://127.0.0.1:{}", addr.port()), bridge);
    let edge = Arc::new(IntegrationEdgeClient::new(cfg).unwrap());
    let svc = checklist_api_integrations::IntegrationApiService::new(
        h.service.store.clone(),
        h.service.identity.clone(),
        edge,
        h.service.registry.clone(),
    );
    (svc, calls, task)
}
