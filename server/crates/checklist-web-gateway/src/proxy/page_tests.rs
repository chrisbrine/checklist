use super::*;

fn read(validator: Option<&str>, limit: usize) -> ReadRequest<'_> {
    ReadRequest {
        validator,
        byte_limit: limit,
        path: "/v1/tickets",
        route: Route::Read(crate::browser_protocol::ReadKind::Tickets),
        caller: admission::Caller::Owner,
        login: "test",
        query: vec![],
        cookie: None,
        received_text: false,
        last_event_id: None,
    }
}

#[tokio::test]
async fn preserves_only_the_matching_304_and_keeps_scope_errors() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let mut receipt = Receipt::new();
    for (etag, status) in [
        ("\"exact\"", Ok(StatusCode::NOT_MODIFIED)),
        ("\"other\"", Err(BAD_GATEWAY)),
    ] {
        let reply = axum::http::Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, etag)
            .body(Vec::new())
            .unwrap();
        let projected = response(
            &read(Some("\"exact\""), 256),
            &session,
            &mut receipt,
            reply.into(),
        )
        .await;
        assert_eq!(projected.map(|value| value.status()), status);
    }
    let reply = axum::http::Response::builder()
        .status(StatusCode::CONFLICT)
        .header(header::CONTENT_TYPE, "application/json")
        .body(r#"{"error":{"code":"CURSOR_RESET"}}"#)
        .unwrap();
    let projected = response(&read(None, 256), &session, &mut receipt, reply.into())
        .await
        .unwrap();
    assert_eq!(projected.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn rejects_reply_above_its_projection_budget() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let reply = axum::http::Response::builder()
        .header(header::CONTENT_TYPE, "application/json")
        .body(vec![b' '; 256 * 1024 + 1])
        .unwrap();
    let result = response(
        &read(None, 256 * 1024),
        &session,
        &mut Receipt::new(),
        reply.into(),
    )
    .await;
    assert_eq!(result.err(), Some(BAD_GATEWAY));
}

#[tokio::test]
async fn scoped_capability_403_is_typed_and_preserves_session() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let projected = response(
        &read(None, 256),
        &session,
        &mut Receipt::new(),
        refusal(StatusCode::FORBIDDEN),
    )
    .await
    .unwrap();
    assert_eq!(projected.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        projected.headers()[header::CONTENT_TYPE],
        "application/json"
    );
    assert_eq!(
        axum::body::to_bytes(projected.into_body(), 256)
            .await
            .unwrap(),
        r#"{"error":{"code":"CAPABILITY_FORBIDDEN"}}"#
    );
    assert!(!session.revoked.is_cancelled());
}

#[tokio::test]
async fn anchor_403_and_scoped_401_revoke_and_return_bare_status() {
    for (route, status) in [
        (Route::Projects, StatusCode::FORBIDDEN),
        (Route::Bootstrap, StatusCode::FORBIDDEN),
        (
            Route::Read(crate::browser_protocol::ReadKind::Tickets),
            StatusCode::UNAUTHORIZED,
        ),
    ] {
        let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
        let mut request = read(None, 256);
        request.route = route;
        let reply = response(&request, &session, &mut Receipt::new(), refusal(status))
            .await
            .unwrap_or_else(axum::response::IntoResponse::into_response);
        assert_eq!(reply.status(), status);
        assert!(reply.headers().get(header::CONTENT_TYPE).is_none());
        assert!(
            axum::body::to_bytes(reply.into_body(), 1)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(session.revoked.is_cancelled());
    }
}

fn refusal(status: StatusCode) -> reqwest::Response {
    axum::http::Response::builder()
        .status(status)
        .body("upstream refusal details")
        .unwrap()
        .into()
}

#[tokio::test]
async fn projects_and_bootstrap_pass_strong_etag_and_matching_304() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    for (route, path) in [
        (Route::Projects, "/v1/projects"),
        (Route::Bootstrap, "/v1/workspace/bootstrap"),
    ] {
        let mut req = read(Some("\"strong-tag\""), 4 * 1024 * 1024);
        req.route = route;
        req.path = path;
        let ok_reply = axum::http::Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ETAG, "\"strong-tag\"")
            .body(r#"{"data":{"projects":[]}}"#)
            .unwrap();
        let ok_out = response(&req, &session, &mut Receipt::new(), ok_reply.into())
            .await
            .unwrap();
        assert_eq!(ok_out.status(), StatusCode::OK);
        assert_eq!(ok_out.headers()[header::ETAG], "\"strong-tag\"");

        let hit_reply = axum::http::Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, "\"strong-tag\"")
            .body(Vec::new())
            .unwrap();
        let mut receipt = Receipt::new();
        let hit_out = response(&req, &session, &mut receipt, hit_reply.into())
            .await
            .unwrap();
        assert_eq!(hit_out.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(hit_out.headers()[header::ETAG], "\"strong-tag\"");
        assert_eq!(receipt.bytes, 0);

        let mismatch = axum::http::Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, "\"different\"")
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            response(&req, &session, &mut Receipt::new(), mismatch.into())
                .await
                .err(),
            Some(BAD_GATEWAY)
        );
    }
}

#[tokio::test]
async fn non_200_error_responses_strip_etag_and_record_bytes() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let payload = r#"{"error":{"code":"NOT_FOUND"}}"#;
    for status in [
        StatusCode::BAD_REQUEST,
        StatusCode::NOT_FOUND,
        StatusCode::CONFLICT,
        StatusCode::PAYLOAD_TOO_LARGE,
    ] {
        let reply = axum::http::Response::builder()
            .status(status)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ETAG, "\"stale-tag\"")
            .body(payload)
            .unwrap();
        let mut receipt = Receipt::new();
        let out = response(&read(None, 256), &session, &mut receipt, reply.into())
            .await
            .unwrap();
        assert_eq!(out.status(), status);
        assert!(out.headers().get(header::ETAG).is_none());
        assert_eq!(receipt.bytes, payload.len());
    }
}

#[tokio::test]
async fn owner_read_admits_410_expired_command_while_projection_reads_reject_it() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let payload = r#"{"error":{"code":"COMMAND_RESULT_EXPIRED"}}"#;
    let owner_reply = axum::http::Response::builder()
        .status(StatusCode::GONE)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ETAG, "\"ignored\"")
        .body(payload)
        .unwrap();
    let mut owner_req = read(None, 256);
    owner_req.route = Route::OwnerRead;
    owner_req.path = "/v1/commands/11111111-2222-4333-8444-555555555555";
    let mut receipt = Receipt::new();
    let out = response(&owner_req, &session, &mut receipt, owner_reply.into())
        .await
        .unwrap();
    assert_eq!(out.status(), StatusCode::GONE);
    assert!(out.headers().get(header::ETAG).is_none());
    assert_eq!(receipt.bytes, payload.len());
    assert!(!session.revoked.is_cancelled());

    let read_reply = axum::http::Response::builder()
        .status(StatusCode::GONE)
        .header(header::CONTENT_TYPE, "application/json")
        .body(payload)
        .unwrap();
    assert_eq!(
        response(&read(None, 256), &session, &mut Receipt::new(), read_reply.into())
            .await
            .err(),
        Some(BAD_GATEWAY)
    );
}

#[tokio::test]
async fn verify_upstream_drains_healthz_body_so_keep_alive_is_reused() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_task = accepts.clone();
    let body = format!(r#"{{"data":{{"pad":"{}"}}}}"#, "x".repeat(16 * 1024));
    let reply = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        accepts_task.fetch_add(1, Ordering::Relaxed);
        serve_two_keep_alive(&mut socket, reply.as_bytes()).await;
    });

    let gateway = fixture_gateway(address);
    gateway.verify_upstream().await.unwrap();
    gateway.verify_upstream().await.unwrap();
    assert_eq!(accepts.load(Ordering::Relaxed), 1);
    server.abort();
}

async fn read_http_head(socket: &mut tokio::net::TcpStream) -> bool {
    use tokio::io::AsyncReadExt;
    let mut req = Vec::new();
    let mut buf = [0u8; 1024];
    while !req.windows(4).any(|w| w == b"\r\n\r\n") {
        match socket.read(&mut buf).await.unwrap() {
            0 => return false,
            n => req.extend_from_slice(&buf[..n]),
        }
    }
    true
}

async fn serve_two_keep_alive(socket: &mut tokio::net::TcpStream, reply: &[u8]) {
    use tokio::io::AsyncWriteExt;
    for _ in 0..2 {
        if !read_http_head(socket).await {
            return;
        }
        socket.write_all(reply).await.unwrap();
    }
}

fn fixture_gateway(address: std::net::SocketAddr) -> Gateway {
    let config = crate::config::Config::fixture(address);
    let api = crate::upstream::fixture(address);
    let (identity, _) = crate::identity::Identity::fixture(
        &config,
        &api,
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
    );
    Gateway::new(config, vec![1; 32], api, identity).unwrap()
}
