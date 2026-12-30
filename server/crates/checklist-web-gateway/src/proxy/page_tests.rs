use super::*;
use crate::browser_protocol::ReadKind;
use axum::http::Response as HttpResponse;
use uuid::Uuid;

fn read(validator: Option<&str>, limit: usize) -> ReadRequest<'_> {
    ReadRequest {
        validator,
        byte_limit: limit,
        path: "/v1/tickets",
        route: Route::Read(ReadKind::Tickets),
        caller: admission::Caller::Owner,
        login: "test",
        query: vec![],
        cookie: None,
        received_text: false,
        last_event_id: None,
    }
}

fn not_modified(etag: &str) -> reqwest::Response {
    HttpResponse::builder()
        .status(StatusCode::NOT_MODIFIED)
        .header(header::ETAG, etag)
        .body(Vec::new())
        .unwrap()
        .into()
}

fn refusal(status: StatusCode) -> reqwest::Response {
    HttpResponse::builder()
        .status(status)
        .body("upstream refusal details")
        .unwrap()
        .into()
}

fn json_reply(status: StatusCode, payload: &str, etag: Option<&str>) -> reqwest::Response {
    let mut builder = HttpResponse::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "application/json");
    if let Some(tag) = etag {
        builder = builder.header(header::ETAG, tag);
    }
    builder.body(payload.to_owned()).unwrap().into()
}

#[tokio::test]
async fn preserves_only_the_matching_304_and_keeps_scope_errors() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let mut receipt = Receipt::new();
    for (etag, status) in [
        ("\"exact\"", Ok(StatusCode::NOT_MODIFIED)),
        ("\"other\"", Err(BAD_GATEWAY)),
    ] {
        let reply = not_modified(etag);
        let projected =
            response(&read(Some("\"exact\""), 256), &session, &mut receipt, reply).await;
        assert_eq!(projected.map(|value| value.status()), status);
    }
    let reply = json_reply(
        StatusCode::CONFLICT,
        r#"{"error":{"code":"CURSOR_RESET"}}"#,
        None,
    );
    let projected = response(&read(None, 256), &session, &mut receipt, reply)
        .await
        .unwrap();
    assert_eq!(projected.status(), StatusCode::CONFLICT);
}

#[tokio::test]
async fn rejects_reply_above_its_projection_budget() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let reply = json_reply(StatusCode::OK, &" ".repeat(256 * 1024 + 1), None);
    let result = response(
        &read(None, 256 * 1024),
        &session,
        &mut Receipt::new(),
        reply,
    )
    .await;
    assert_eq!(result.err(), Some(BAD_GATEWAY));
}

#[tokio::test]
async fn scoped_capability_403_is_typed_and_preserves_session() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let reply = refusal(StatusCode::FORBIDDEN);
    let projected = response(&read(None, 256), &session, &mut Receipt::new(), reply)
        .await
        .unwrap();
    assert_eq!(projected.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        projected.headers()[header::CONTENT_TYPE],
        "application/json"
    );
    let body = axum::body::to_bytes(projected.into_body(), 256)
        .await
        .unwrap();
    assert_eq!(body, r#"{"error":{"code":"CAPABILITY_FORBIDDEN"}}"#);
    assert!(!session.revoked.is_cancelled());
}

#[tokio::test]
async fn anchor_403_and_scoped_401_revoke_and_return_bare_status() {
    for (route, status) in [
        (Route::Projects, StatusCode::FORBIDDEN),
        (Route::Bootstrap, StatusCode::FORBIDDEN),
        (Route::Read(ReadKind::Tickets), StatusCode::UNAUTHORIZED),
    ] {
        let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
        let mut request = read(None, 256);
        request.route = route;
        let reply = response(&request, &session, &mut Receipt::new(), refusal(status))
            .await
            .unwrap_or_else(IntoResponse::into_response);
        assert_eq!(reply.status(), status);
        assert!(reply.headers().get(header::CONTENT_TYPE).is_none());
        let body = axum::body::to_bytes(reply.into_body(), 1).await.unwrap();
        assert!(body.is_empty());
        assert!(session.revoked.is_cancelled());
    }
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
        let ok_reply = json_reply(
            StatusCode::OK,
            r#"{"data":{"projects":[]}}"#,
            Some("\"strong-tag\""),
        );
        let ok_out = response(&req, &session, &mut Receipt::new(), ok_reply)
            .await
            .unwrap();
        assert_eq!(ok_out.status(), StatusCode::OK);
        assert_eq!(ok_out.headers()[header::ETAG], "\"strong-tag\"");

        let mut receipt = Receipt::new();
        let hit_out = response(&req, &session, &mut receipt, not_modified("\"strong-tag\""))
            .await
            .unwrap();
        assert_eq!(hit_out.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(hit_out.headers()[header::ETAG], "\"strong-tag\"");
        assert_eq!(receipt.bytes, 0);

        let mismatch = response(
            &req,
            &session,
            &mut Receipt::new(),
            not_modified("\"different\""),
        )
        .await;
        assert_eq!(mismatch.err(), Some(BAD_GATEWAY));
    }
}

async fn assert_admitted_error(
    req: &ReadRequest<'_>,
    session: &Session,
    status: StatusCode,
    payload: &str,
) {
    let mut receipt = Receipt::new();
    let reply = json_reply(status, payload, Some("\"tag\""));
    let out = response(req, session, &mut receipt, reply).await.unwrap();
    assert_eq!(out.status(), status);
    assert!(out.headers().get(header::ETAG).is_none());
    assert_eq!(receipt.bytes, payload.len());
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
        assert_admitted_error(&read(None, 256), &session, status, payload).await;
    }
}

#[tokio::test]
async fn owner_read_admits_410_412_428_command_outcomes_while_projection_reads_reject_them() {
    let (_, session) = Sessions::default().establish(None, "test", false).unwrap();
    let mut owner_req = read(None, 256);
    owner_req.route = Route::OwnerRead;
    owner_req.path = "/v1/commands/11111111-2222-4333-8444-555555555555";
    for (status, payload) in [
        (
            StatusCode::GONE,
            r#"{"error":{"code":"COMMAND_RESULT_EXPIRED"}}"#,
        ),
        (
            StatusCode::PRECONDITION_FAILED,
            r#"{"error":{"code":"REVISION_CONFLICT"}}"#,
        ),
        (
            StatusCode::PRECONDITION_REQUIRED,
            r#"{"error":{"code":"REVISION_REQUIRED"}}"#,
        ),
    ] {
        assert_admitted_error(&owner_req, &session, status, payload).await;
        assert!(!session.revoked.is_cancelled());
        let reply = json_reply(status, payload, None);
        let rejected = response(&read(None, 256), &session, &mut Receipt::new(), reply).await;
        assert_eq!(rejected.err(), Some(BAD_GATEWAY));
    }
}

#[tokio::test]
async fn verify_upstream_drains_healthz_body_so_keep_alive_is_reused() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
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
    let (mut req, mut buf) = (Vec::new(), [0u8; 1024]);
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
    let (identity, _) =
        crate::identity::Identity::fixture(&config, &api, Uuid::new_v4(), Uuid::new_v4());
    Gateway::new(config, vec![1; 32], api, identity).unwrap()
}
