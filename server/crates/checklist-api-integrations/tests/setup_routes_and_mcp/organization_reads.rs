//! Exercise owner HTTP reads, the real edge protocol and the PostgreSQL grant checks.

use super::TestHarness;
use serde_json::{Value, json};

async fn get(h: &TestHarness, token: &str, id: &str, query: &str) -> (u16, Value) {
    let base = &h.base_url;
    let response = h
        .http
        .get(format!(
            "{base}/v1/queries/integration_scopes_list?connection_id={id}&{query}"
        ))
        .bearer_auth(token)
        .send()
        .await
        .unwrap();
    assert_eq!(response.headers()["cache-control"], "no-store");
    (
        response.status().as_u16(),
        serde_json::from_slice(&response.bytes().await.unwrap()).unwrap(),
    )
}

#[checklist_test_pg::integration_test]
async fn membership_is_owner_only_and_returns_only_account_labels() {
    let h = TestHarness::open().await;
    let id = h.connect_github_vault().await;
    let query = "organizations_only=true";
    let (status, body) = get(&h, &h.owner_token, &id, query).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["data"],
        json!({"connection_id":id,"provider_id":"github",
        "organizations":[{"id":"acme","display_name":"acme"}],"has_more":false})
    );
    for bearer in [&h.orch_token, &h.agent_a_token, &h.browser_token] {
        assert_eq!(get(&h, bearer, &id, query).await.0, 403);
        assert_eq!(get(&h, bearer, &id, "organization=acme").await.0, 403);
    }
    for bad in [
        "organization=",
        "organization=..",
        "organization=one%2Ftwo",
        "organization=acme&organizations_only=true",
        "organizations_only=1",
        "organization=a&organization=b",
    ] {
        assert_eq!(get(&h, &h.owner_token, &id, bad).await.0, 400, "{bad}");
    }
    let denied = get(
        &h,
        &h.owner_token,
        &id,
        "organizations_only=true&project_id=ungranted",
    )
    .await;
    assert_ne!(denied.0, 200);
    assert!(denied.1.get("data").is_none());
    h.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn continuation_is_bound_to_request_and_connection_revision() {
    let h = TestHarness::open().await;
    let id = h.connect_github_vault().await;
    let owner = &h.owner_token;
    let filter = "organization=Acme&project_id=proj-a&limit=1";
    let (status, body) = get(&h, owner, &id, filter).await;
    assert_eq!(status, 200, "{body}");
    let cursor = body["data"]["next_cursor"].as_str().unwrap();
    assert_ne!(cursor, "1");
    assert_eq!(body["data"]["scopes"][0]["canonical_id"], "acme/checklist");
    let next = format!("{filter}&cursor={cursor}");
    let (_, second) = get(&h, owner, &id, &next).await;
    assert_eq!(
        second["data"]["scopes"][0]["canonical_id"],
        "acme/public-site"
    );
    assert!(second["data"].get("next_cursor").is_none());
    for changed in [
        next.replace("Acme", "other"),
        next.replace("proj-a", "proj-b"),
        next.replace("limit=1", "limit=2"),
        format!("{next}&query=site"),
        next.replace("organization=Acme", "organizations_only=true"),
        format!("{filter}&cursor=1"),
    ] {
        let (code, error) = get(&h, owner, &id, &changed).await;
        assert_ne!(code, 200, "{error}");
        assert!(error.get("data").is_none());
    }
    let (status, change) = h
        .call_mcp(
            &h.orch_token,
            "integration_connection_edit",
            json!({"connection_id":id,"expected_revision":1,"account_display":"changed"}),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(status, 200, "{change}");
    assert_ne!(get(&h, owner, &id, &next).await.0, 200);
    let (_, empty) = get(&h, owner, &id, "organization=acm&workspace_slug=checklist").await;
    assert_eq!(empty["data"]["scopes"], json!([]));
    assert_eq!(empty["data"]["suggestions"], json!([]));
    h.teardown().await;
}

async fn connect_sentry(h: &TestHarness) -> String {
    let (st, reply) = h
        .owner_command(
            "integration_connect",
            None,
            &json!({"provider_id":"sentry","setup_method":"vault_reference",
            "vault_secret_name":"CHECKLIST_SENTRY_TOKEN"}),
        )
        .await;
    assert_eq!(st, 200, "{reply}");
    assert_eq!(reply["data"]["connection"]["host"], "sentry.io");
    reply["data"]["connection"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn link_sentry(h: &TestHarness, conn: &str, project: &str) -> (u16, Value) {
    h.owner_command(
        "integration_link_create",
        Some(project),
        &json!({"connection_id":conn, "external_scope":"acme/checklist"}),
    )
    .await
}

async fn import_sentry(h: &TestHarness, link: &str) -> checklist_store_integrations::IntakeOutcome {
    let mut input = super::super::mcp_helper::build_seed_intake_input(h, link, "101");
    input.url = "https://acme.sentry.io/issues/101/".into();
    input.default_triage_name = "Sentry errors".into();
    h.service
        .store
        .integrations()
        .import_item_atomic(&input)
        .await
        .unwrap()
}

#[checklist_test_pg::integration_test]
async fn regional_and_neutral_sentry_accounts_share_link_and_import_identity() {
    use checklist_store_integrations::IntakeOutcome;
    let h = TestHarness::open().await;
    let legacy = connect_sentry(&h).await;
    let (status, reply) = link_sentry(&h, &legacy, "proj-a").await;
    assert_eq!(status, 200, "{reply}");
    let link = reply["data"]["link"]["id"].as_str().unwrap();
    seed_regional_identity(&h, &legacy, link).await;
    let IntakeOutcome::Created { item, .. } = import_sentry(&h, link).await else {
        panic!("expected a prior import");
    };
    assert_eq!(item.identity.host, "de.sentry.io");
    let conn = connect_sentry(&h).await;
    assert_ne!(legacy, conn);
    verify_sentry_reads(&h, &conn).await;
    let (status, duplicate) = link_sentry(&h, &conn, "proj-b").await;
    assert_eq!(status, 409, "{duplicate}");
    assert_eq!(
        duplicate["error"]["code"],
        "INTEGRATION_SCOPE_ALREADY_LINKED"
    );
    assert_eq!(
        duplicate["error"]["details"]["existing_project_name"],
        "Alpha"
    );
    let (status, removed) = h
        .owner_command(
            "integration_link_remove",
            Some("proj-a"),
            &json!({"link_id":link,"expected_revision":1}),
        )
        .await;
    assert_eq!(status, 200, "{removed}");
    let (status, relinked) = link_sentry(&h, &conn, "proj-a").await;
    assert_eq!(status, 200, "{relinked}");
    assert_eq!(relinked["data"]["link"]["host"], "de.sentry.io");
    let id = relinked["data"]["link"]["id"].as_str().unwrap();
    assert!(
        matches!(import_sentry(&h, id).await, IntakeOutcome::AlreadyImported(prior) if prior.id == item.id)
    );
    h.teardown().await;
}

async fn verify_sentry_reads(h: &TestHarness, conn: &str) {
    let (status, listed) = get(
        h,
        &h.owner_token,
        conn,
        "organization=acme&project_id=proj-a",
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["data"]["scopes"][0]["linked_project_name"], "Alpha");
    let path = format!(
        "/v1/queries/integration_link_preview?connection_id={conn}&project_id=proj-a&external_scope=acme%2Fchecklist"
    );
    let (status, preview) = h.http_get(&path, &h.owner_token).await;
    assert_eq!(status, 200, "{preview}");
    assert_eq!(preview["data"]["matching_count"], 1);
    assert_eq!(preview["data"]["already_imported"], 1);
}

async fn seed_regional_identity(h: &TestHarness, legacy: &str, link: &str) {
    // Seed the pre-upgrade storage identity in this disposable database.
    sqlx::query("UPDATE checklist.integration_connections SET host='de.sentry.io' WHERE id=$1")
        .bind(legacy)
        .execute(&h.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.integration_links SET host='de.sentry.io' WHERE id=$1")
        .bind(link)
        .execute(&h.pool)
        .await
        .unwrap();
}
