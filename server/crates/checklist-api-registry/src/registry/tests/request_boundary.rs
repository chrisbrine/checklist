use super::*;
use checklist_domain::media_authoring::canonical_query_filter;

#[tokio::test]
async fn public_mcp_refuses_each_legacy_http_method() {
    let Some(fixture) = Fixture::start_with(true).await else {
        return;
    };
    let token = fixture.agent(WORKER, "worker", &["project_list"]).await;
    let request = format!(
        "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json"
    );
    for version in ["2025-11-25", "2025-03-26"] {
        assert_legacy_methods(&fixture, &token, version).await;
        assert_legacy_posts(&fixture, &request, version).await;
    }
    let result = fixture
        .rpc(&token, "ping", None, json!({}), (JSON, ""))
        .await;
    assert_eq!(result["result"], json!({}));
}

async fn assert_legacy_methods(fixture: &Fixture, token: &str, version: &str) {
    for method in ["GET", "DELETE", "PUT", "PATCH", "HEAD", "OPTIONS"] {
        let route = format!(
            "{method} /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nMcp-Protocol-Version: {version}"
        );
        assert_eq!(fixture.request(&route, "").await.0, 404, "{method}");
    }
}

async fn assert_legacy_posts(fixture: &Fixture, request: &str, version: &str) {
    let session = Uuid::new_v4();
    for (method, args) in [
        ("initialize", json!({"protocolVersion":version})),
        ("notifications/initialized", json!({})),
        ("ping", json!({})),
        ("tools/list", json!({})),
        ("tools/call", json!({"name":"project_list","arguments":{}})),
        ("resources/list", json!({})),
        (
            "resources/read",
            json!({"uri":"checklist://service/status"}),
        ),
    ] {
        let mut body = json!({"jsonrpc":"2.0","method":method,"params":args});
        if method != "notifications/initialized" {
            body["id"] = json!(1);
        }
        let wire = body.to_string();
        let explicit = format!("{request}\r\nMcp-Protocol-Version: {version}");
        assert_eq!(fixture.request(request, &wire).await.0, 400, "{method}");
        assert_eq!(fixture.request(&explicit, &wire).await.0, 400, "{method}");
        let fenced = format!(
            "{request}\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: {method}\r\nMcp-Session-Id: {session}"
        );
        assert_eq!(fixture.request(&fenced, &wire).await.0, 400, "{method}");
    }
}

#[tokio::test]
async fn each_get_json_route_uses_the_composed_arena() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let token = fixture.agent(WORKER, "worker", &["project_list"]).await;
    for path in [
        "/v1/tickets".into(),
        format!("/v1/projects/{PROJECT}/tickets"),
    ] {
        assert_ticket_filters(&fixture, &token, &path).await;
    }
    for (method, query) in [
        ("media_item_page", compound(json!({"list":{}}))),
        ("media_item_counts", compound(json!({"has_note":true}))),
        ("media_approved_examples", compound(json!({"examples":{}}))),
        ("media_approved_examples", "examples=%7B%7D".into()),
        (
            "media_rework_preview",
            compound(json!({"items":[{"item_id":"item"}]})),
        ),
        ("media_rework_preview", "items=%5B%5D".into()),
    ] {
        expect_busy(
            &fixture,
            &token,
            &format!("/v1/queries/{method}"),
            &format!("project_id={PROJECT}&{query}"),
        )
        .await;
    }
    expect_busy(
        &fixture,
        &token,
        &format!("/v1/projects/{PROJECT}/review-requests/review/context"),
        &compound(json!({"evidence_refs":[]})),
    )
    .await;
}

async fn assert_ticket_filters(fixture: &Fixture, token: &str, path: &str) {
    for query in [
        "view=%7B%7D".into(),
        "fields=%5B%5D".into(),
        "keys=%5B%5D".into(),
        "status_ids=%5B%5D".into(),
        compound(json!({"view":{}})),
    ] {
        expect_busy(fixture, token, path, &query).await;
    }
}

fn compound(json: Value) -> String {
    format!(
        "filter={}",
        encode_secret(&canonical_query_filter(&json).unwrap())
    )
}

async fn expect_busy(fixture: &Fixture, token: &str, path: &str, query: &str) {
    let request = format!(
        "GET {path}?{query} HTTP/1.1\r\nAuthorization: Bearer {token}\r\nX-Core-Test-Budget: query"
    );
    assert_eq!(fixture.request(&request, "").await.0, 429, "{path}?{query}");
}

#[tokio::test]
async fn malformed_project_cannot_recover_an_unscoped_mcp_receipt() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let worker = fixture
        .agent(
            WORKER,
            "worker",
            &["message_send", "project_list", "session_inbox"],
        )
        .await;
    fixture
        .agent(REVIEWER, "reviewer", &["session_inbox"])
        .await;
    let sent = send_note(&fixture, &worker, REVIEWER, "Fixture receipt").await;
    let id = sent["command_id"].as_str().unwrap();
    let omitted = fixture
        .call(
            &worker,
            "command_status",
            json!({"command_id":id}),
            JSON,
            "",
        )
        .await;
    assert_eq!(omitted["command_id"], id);
    let invalid = fixture
        .call(
            &worker,
            "command_status",
            json!({"command_id":id,"project_id":5}),
            JSON,
            "",
        )
        .await;
    assert_eq!(invalid["error"]["code"], "INVALID_INPUT");
    let inbox = fixture
        .call(
            &worker,
            "session_inbox",
            json!({"project_id":null}),
            JSON,
            "",
        )
        .await;
    assert_eq!(inbox["error"]["code"], "INVALID_INPUT");
}
