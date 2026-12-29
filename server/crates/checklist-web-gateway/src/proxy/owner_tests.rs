use super::*;

#[tokio::test]
async fn rejects_duplicate_arguments() {
    invalid(r#"{"project_id":"p","args":{"body":"first","body":"second"}}"#).await;
}

#[tokio::test]
async fn rejects_explicit_null_command_id() {
    invalid(r#"{"project_id":"p","args":{"body":"test"},"command_id":null}"#).await;
}

#[tokio::test]
async fn accepts_installation_scoped_command_without_project_id() {
    let input = parse_body(
        Body::from(r#"{"args":{"name":"New Project","prefix":"NP"}}"#),
        "project_create",
        None,
    )
    .await
    .expect("project_create has no project_id");
    assert_eq!(input.project_id, None);
    assert_eq!(input.args["name"], "New Project");
}

#[tokio::test]
async fn inherits_path_project_when_body_omits_it() {
    let selector = checklist_domain::browser_selector::encode("project-a").unwrap();
    let decoded = resolve_path_project(Some(&selector)).unwrap();
    let input = parse_body(
        Body::from(r#"{"args":{"name":"icon.png","size":12}}"#),
        "upload_reserve",
        decoded.as_deref(),
    )
    .await
    .expect("upload_reserve inherits decoded project from p1 selector");
    assert_eq!(input.project_id.as_deref(), Some("project-a"));
    assert_eq!(
        parse_body(
            Body::from(r#"{"project_id":"other","args":{}}"#),
            "upload_reserve",
            decoded.as_deref(),
        )
        .await
        .err(),
        Some(StatusCode::BAD_REQUEST)
    );
}

#[test]
fn pending_uploads_register_and_take_are_single_use_and_session_bound() {
    let uploads = super::super::media::upload::PendingUploads::default();
    let upload_id = "11111111-1111-4111-8111-111111111111";
    let expires = (time::OffsetDateTime::now_utc() + time::Duration::seconds(120))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let raw = json!({
        "url": format!(
            "https://{}/checklist-managed/staging/{upload_id}/shot.png?X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Credential=k%2F20261229%2Fgarage%2Fs3%2Faws4_request&X-Amz-Date=20261229T120000Z&X-Amz-Expires=120&X-Amz-SignedHeaders=content-length%3Bhost%3Bx-amz-checksum-sha256%3Bx-checklist-grant&X-Amz-Signature={}",
            super::super::OBJECT_AUTHORITY,
            "a".repeat(64)
        ),
        "expires_at": expires,
        "headers": {
            "content-length": "12",
            "x-amz-checksum-sha256": "b".repeat(44),
            "x-checklist-grant": "v1.grant"
        }
    });
    let rewritten = uploads
        .register("sess-1", "project-a", upload_id, &raw)
        .expect("register valid staged PUT");
    let token = rewritten["upload_token"].as_str().unwrap().to_owned();
    assert!(rewritten["path"].as_str().unwrap().starts_with("/v1/web/projects/p1_"));
    assert_eq!(uploads.take("sess-2", "project-a", upload_id, &token).err(), Some(StatusCode::FORBIDDEN));
    assert_eq!(uploads.take("sess-1", "project-b", upload_id, &token).err(), Some(StatusCode::FORBIDDEN));
    assert!(uploads.take("sess-1", "project-a", upload_id, &token).is_ok());
    assert_eq!(uploads.take("sess-1", "project-a", upload_id, &token).err(), Some(StatusCode::FORBIDDEN));
}

async fn invalid(input: &'static str) {
    assert_eq!(
        parse_body(Body::from(input), "message_send", None)
            .await
            .err(),
        Some(StatusCode::BAD_REQUEST)
    );
}

async fn broken_chunk() -> std::result::Result<axum::body::Bytes, std::io::Error> {
    Err(std::io::Error::other("broken pipe"))
}

#[tokio::test]
async fn parse_body_classifies_length_limit_as_413_and_io_error_as_400() {
    let oversized = vec![b'a'; command_body_limit("message_send") + 1];
    assert_eq!(
        parse_body(Body::from(oversized), "message_send", None)
            .await
            .err(),
        Some(StatusCode::PAYLOAD_TOO_LARGE)
    );
    let failing = Body::from_stream(futures_util::stream::once(broken_chunk()));
    assert_eq!(
        parse_body(failing, "message_send", None).await.err(),
        Some(StatusCode::BAD_REQUEST)
    );
}

#[test]
fn owner_error_response_records_receipt_bytes() {
    let mut receipt = Receipt::new();
    let forbidden = error_response(StatusCode::FORBIDDEN, "CAPABILITY_FORBIDDEN", &mut receipt);
    assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        receipt.bytes,
        super::super::page::CAPABILITY_FORBIDDEN_BYTES
    );

    let mut conflict_receipt = Receipt::new();
    let conflict = error_response(StatusCode::CONFLICT, "CONFLICT", &mut conflict_receipt);
    assert_eq!(conflict.status(), StatusCode::CONFLICT);
    assert!(conflict_receipt.bytes > 0);
}

#[tokio::test]
async fn handle_owner_write_records_owner_caller_and_bytes_on_refusal() {
    let addr: std::net::SocketAddr = "127.0.0.1:9".parse().unwrap();
    let mut config = crate::config::Config::fixture(addr);
    config.allow_owner_writes = true;
    let api = crate::upstream::fixture(addr);
    let (identity, _) = crate::identity::Identity::fixture(
        &config,
        &api,
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
    );
    let gateway = Gateway::new(config, vec![1; 32], api, identity).unwrap();
    let request = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/v1/commands/task_create?extra=1")
        .header("x-checklist-verified-user", "fixture")
        .header("x-checklist-verified-origin", "https://fixture.test")
        .header("sec-fetch-site", "same-origin")
        .header("sec-fetch-mode", "cors")
        .header("sec-fetch-dest", "empty")
        .header(header::ORIGIN, "https://fixture.test")
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::empty())
        .unwrap();
    let (parts, body) = request.into_parts();
    let mut receipt = Receipt::new();
    let out = gateway
        .owner_write(&parts, body, "task_create", None, &mut receipt)
        .await;
    assert_eq!(out.status(), StatusCode::BAD_REQUEST);
    assert_eq!(receipt.caller, "owner");
    assert!(receipt.bytes > 0);
}
