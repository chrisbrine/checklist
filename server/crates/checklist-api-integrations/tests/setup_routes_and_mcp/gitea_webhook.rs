//! Gitea webhook secret provisioning, rotation, disablement, and zero-plaintext persistence (`CL-754`).

use serde_json::json;

use super::fixture::TestHarness;

#[tokio::test]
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
