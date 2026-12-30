#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the 3I production registry and HTTPS server"
)]
async fn transport_profiles_and_private_hooks() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "transport-worker", CAPS))
        .await;
    let access = &worker.access_token;
    assert_transport_authentication(&server, access, &machine.access_token).await;
    assert_modern_https_catalog(&server, &worker).await;
    for version in ["2025-11-25", "2025-03-26"] {
        assert_legacy_https_refused(&server, access, version).await;
    }
    assert_transport_resources(&server, access).await;
    assert_private_hooks_are_hidden(&server, &worker).await;
}

async fn assert_transport_authentication(server: &Assembly, access: &str, machine_access: &str) {
    let malformed = server
        .request(Method::POST, "/mcp")
        .header(header::CONTENT_TYPE, "application/json")
        .body("{invalid");
    let anonymous = send(malformed.try_clone().unwrap()).await;
    assert_eq!(anonymous.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(anonymous.headers()[header::CONNECTION], "close");
    let bad_origin = send(
        malformed
            .try_clone()
            .unwrap()
            .bearer_auth(access)
            .header(header::ORIGIN, "https://outside.invalid"),
    )
    .await;
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    assert_eq!(bad_origin.headers()[header::CONNECTION], "close");
    let wrong_audience = send(malformed.bearer_auth(machine_access)).await;
    assert_eq!(wrong_audience.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(wrong_audience.headers()[header::CONNECTION], "close");
}

async fn assert_modern_https_catalog(server: &Assembly, worker: &Credentials) {
    let access = &worker.access_token;
    let modern_get = send(
        server
            .get("/mcp", worker)
            .header("Mcp-Protocol-Version", PROTOCOL),
    )
    .await;
    assert_eq!(modern_get.status(), StatusCode::NOT_FOUND);
    let modern_reply = send(modern(server, access, "tools/list", json!({}))).await;
    assert_eq!(modern_reply.status(), StatusCode::OK);
    assert!(!modern_reply.headers().contains_key(header::CONNECTION));
    assert!(!modern_reply.headers().contains_key("mcp-session-id"));
    let json_catalog: Value = serde_json::from_slice(&modern_reply.bytes().await.unwrap()).unwrap();
    assert_request_sse_catalog(server, access, &json_catalog).await;
}

async fn assert_request_sse_catalog(server: &Assembly, access: &str, json_catalog: &Value) {
    let (client, request) = modern(server, access, "tools/list", json!({})).build_split();
    let mut request = request.unwrap();
    request.headers_mut().insert(
        header::ACCEPT,
        header::HeaderValue::from_static("text/event-stream"),
    );
    let reply = client.execute(request).await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(reply.headers()[header::CONTENT_TYPE], "text/event-stream");
    assert!(!reply.headers().contains_key(header::CONNECTION));
    let body = reply.bytes().await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    let data = body
        .strip_prefix("event: message\ndata: ")
        .unwrap()
        .trim_end();
    assert_eq!(&serde_json::from_str::<Value>(data).unwrap(), json_catalog);
}

async fn assert_legacy_https_refused(server: &Assembly, access: &str, version: &str) {
    let initialize = rpc(
        1,
        "initialize",
        json!({
            "protocolVersion": version, "capabilities": {},
            "clientInfo": {"name": "checklist-3i", "version": "1"},
        }),
    );
    let implicit = send(legacy(server, access, &initialize)).await;
    assert_eq!(implicit.status(), StatusCode::BAD_REQUEST, "{version}");
    assert!(!implicit.headers().contains_key("mcp-session-id"));

    let session = uuid::Uuid::new_v4().to_string();
    let listed = rpc(2, "tools/list", json!({}));
    for request in [
        legacy(server, access, &initialize).header("Mcp-Protocol-Version", version),
        legacy(server, access, &listed)
            .header("Mcp-Protocol-Version", version)
            .header("Mcp-Session-Id", &session),
        modern(server, access, "tools/list", json!({})).header("Mcp-Session-Id", &session),
    ] {
        let reply = send(request).await;
        assert_eq!(reply.status(), StatusCode::BAD_REQUEST, "{version}");
        assert!(!reply.headers().contains_key("mcp-session-id"));
    }
    for method in [Method::GET, Method::DELETE] {
        let reply = send(
            server
                .request(method, "/mcp")
                .bearer_auth(access)
                .header(header::ACCEPT, "text/event-stream")
                .header("Mcp-Protocol-Version", version)
                .header("Mcp-Session-Id", &session),
        )
        .await;
        assert_eq!(reply.status(), StatusCode::NOT_FOUND);
    }
}

async fn assert_transport_resources(server: &Assembly, access: &str) {
    let (headers, reply) = json_response(
        modern(server, access, "resources/list", json!({})),
        StatusCode::OK,
    )
    .await;
    assert!(!headers.contains_key("mcp-session-id"));
    let resources = reply["result"]["resources"]
        .as_array()
        .expect("resources/list");
    for uri in ["checklist://service/status", "checklist://projects"] {
        assert!(resources.iter().any(|resource| resource["uri"] == uri));
    }
    let unknown = send(modern(server, access, "nonexistent_test_method", json!({}))).await;
    assert!(matches!(
        unknown.status(),
        StatusCode::OK | StatusCode::BAD_REQUEST
    ));
    let reply: Value = serde_json::from_slice(&unknown.bytes().await.unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], -32601);
    assert!(reply.get("result").is_none());
}

async fn assert_private_hooks_are_hidden(server: &Assembly, worker: &Credentials) {
    let access = &worker.access_token;
    for (method, path) in [
        (Method::POST, "/v1/host/hooks/codex/confirm"),
        (Method::GET, "/v1/host/hooks/codex/pickup"),
        (Method::GET, "/readyz"),
        (Method::GET, "/metrics"),
    ] {
        let forbidden = send(server.request(method, path).bearer_auth(access)).await;
        assert_eq!(
            forbidden.status(),
            StatusCode::NOT_FOUND,
            "{path} must not be publicly forwarded"
        );
    }
    for method in PRIVATE_HOOKS {
        assert_assembled_refusal(
            server, access, method, json!({
                "project_id":PROJECT,"command_id":uuid::Uuid::new_v4(),"session_id":worker.issuer_id,
            }), "TOOL_UNAVAILABLE",
        ).await;
    }
}
