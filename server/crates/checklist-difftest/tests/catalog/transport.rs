#[tokio::test]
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
    let alternate = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "transport-alternate", CAPS),
        )
        .await;
    let access = &worker.access_token;
    assert_transport_authentication(&server, access, &machine.access_token).await;
    let actual = modern_https_catalog(&server, &worker).await;
    for version in ["2025-11-25", "2025-03-26"] {
        let session = initialize_legacy_session(&server, access, version).await;
        let list = rpc(2, "tools/list", json!({}));
        assert_legacy_issuer_scope(&server, &alternate.access_token, version, &session, &list)
            .await;
        let legacy_tools = legacy_catalog(&server, access, version, &session).await;
        assert_catalogs("legacy versus modern HTTPS", &actual, &legacy_tools);
        assert_tls_exposes_legacy_post_only(&server, &worker, version, &session, &list).await;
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
    let bad_origin = send(
        malformed
            .try_clone()
            .unwrap()
            .bearer_auth(access)
            .header(header::ORIGIN, "https://outside.invalid"),
    )
    .await;
    assert_eq!(bad_origin.status(), StatusCode::FORBIDDEN);
    let wrong_audience = send(malformed.bearer_auth(machine_access)).await;
    assert_eq!(wrong_audience.status(), StatusCode::UNAUTHORIZED);
}

async fn modern_https_catalog(server: &Assembly, worker: &Credentials) -> BTreeMap<String, Value> {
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
    assert_eq!(modern_reply.headers()[header::CONNECTION], "close");
    assert!(!modern_reply.headers().contains_key("mcp-session-id"));
    let json_catalog: Value = serde_json::from_slice(&modern_reply.bytes().await.unwrap()).unwrap();
    assert_request_sse_catalog(server, access, &json_catalog).await;
    direct_catalog(server, access).await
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
    assert_eq!(reply.headers()[header::CONNECTION], "close");
    let body = reply.bytes().await.unwrap();
    let body = std::str::from_utf8(&body).unwrap();
    let data = body
        .strip_prefix("event: message\ndata: ")
        .unwrap()
        .trim_end();
    assert_eq!(&serde_json::from_str::<Value>(data).unwrap(), json_catalog);
}

async fn initialize_legacy_session(server: &Assembly, access: &str, version: &str) -> String {
    let initialize = rpc(
        1,
        "initialize",
        json!({
            "protocolVersion":version, "capabilities":{},
            "clientInfo":{"name":"checklist-3i","version":"1"},
        }),
    );
    let (headers, reply) = json_response(legacy(server, access, &initialize), StatusCode::OK).await;
    assert_eq!(reply["result"]["protocolVersion"], version);
    assert_ne!(
        reply["result"]["capabilities"]["tools"]["listChanged"],
        true
    );
    let session = headers["mcp-session-id"]
        .to_str()
        .expect("legacy session header");
    assert!(!session.is_empty());
    let notify = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
    let notification = send(
        legacy(server, access, &notify)
            .header("Mcp-Protocol-Version", version)
            .header("Mcp-Session-Id", session),
    )
    .await;
    assert_eq!(notification.status(), StatusCode::ACCEPTED);
    session.to_owned()
}

async fn assert_legacy_issuer_scope(
    server: &Assembly,
    alternate_access: &str,
    version: &str,
    session: &str,
    list: &Value,
) {
    let cross_issuer = send(
        legacy(server, alternate_access, list)
            .header("Mcp-Protocol-Version", version)
            .header("Mcp-Session-Id", session),
    )
    .await;
    assert!(matches!(
        cross_issuer.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN | StatusCode::NOT_FOUND
    ));
}

async fn legacy_catalog(
    server: &Assembly,
    access: &str,
    version: &str,
    session: &str,
) -> BTreeMap<String, Value> {
    let mut items = BTreeMap::new();
    let mut cursor = Value::Null;
    for _ in 0..16 {
        let params = list_params(&cursor);
        let (_, reply) = json_response(
            legacy(server, access, &rpc(2, "tools/list", params))
                .header("Mcp-Protocol-Version", version)
                .header("Mcp-Session-Id", session),
            StatusCode::OK,
        )
        .await;
        cursor = append_tools(&mut items, &reply);
        if cursor.is_null() {
            break;
        }
    }
    assert!(cursor.is_null(), "legacy catalog exceeds 16 pages");
    items
}

async fn assert_tls_exposes_legacy_post_only(
    server: &Assembly,
    worker: &Credentials,
    version: &str,
    session: &str,
    list: &Value,
) {
    let access = &worker.access_token;
    let (_, invalid_cursor) = json_response(
        legacy(
            server,
            access,
            &rpc(3, "tools/list", json!({"cursor":"stale"})),
        )
        .header("Mcp-Protocol-Version", version)
        .header("Mcp-Session-Id", session),
        StatusCode::BAD_REQUEST,
    )
    .await;
    assert_eq!(invalid_cursor["error"]["code"], -32602);
    for method in [Method::GET, Method::DELETE] {
        let reply = send(
            server
                .request(method, "/mcp")
                .bearer_auth(access)
                .header(header::ACCEPT, "text/event-stream")
                .header("Mcp-Protocol-Version", version)
                .header("Mcp-Session-Id", session),
        )
        .await;
        assert_eq!(reply.status(), StatusCode::NOT_FOUND);
    }
    let listed = send(
        legacy(server, access, list)
            .header("Mcp-Protocol-Version", version)
            .header("Mcp-Session-Id", session),
    )
    .await;
    assert_eq!(listed.status(), StatusCode::OK);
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
