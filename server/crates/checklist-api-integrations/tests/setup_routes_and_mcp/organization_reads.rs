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

#[tokio::test]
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

#[tokio::test]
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
