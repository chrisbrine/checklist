use super::*;
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{Request, State},
    response::{IntoResponse, Response},
    routing::post,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::browser_write::{CHALLENGE_PATH, PROOF_PURPOSE};
use checklist_domain::identity::Digest;
use ring::{digest, signature};
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use uuid::Uuid;

const SEND: &str = "/v1/commands/message_send";

#[test]
fn owner_write_requires_the_exact_origin_csrf_and_enabled_gateway() {
    let mut config = config();
    let mut headers = headers();
    headers.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    assert_eq!(
        admission::owner_write(&headers, &config),
        Err(StatusCode::FORBIDDEN)
    );
    config.allow_owner_writes = true;
    assert_eq!(admission::owner_write(&headers, &config), Ok(()));
    assert_eq!(
        admission::require_csrf(&headers, "expected"),
        Err(StatusCode::FORBIDDEN)
    );
    headers.insert(
        "x-checklist-web-csrf",
        HeaderValue::from_static("different"),
    );
    assert_eq!(
        admission::require_csrf(&headers, "expected"),
        Err(StatusCode::FORBIDDEN)
    );
    headers.insert("x-checklist-web-csrf", HeaderValue::from_static("expected"));
    assert_eq!(admission::require_csrf(&headers, "expected"), Ok(()));
    headers.insert(
        header::ORIGIN,
        HeaderValue::from_static("https://wrong.example"),
    );
    assert_eq!(
        admission::owner_write(&headers, &config),
        Err(StatusCode::FORBIDDEN)
    );
    headers.remove(header::ORIGIN);
    assert_eq!(
        admission::owner_write(&headers, &config),
        Err(StatusCode::FORBIDDEN)
    );
}

#[test]
fn owner_reads_commands_and_uploads_gate_on_enabled_owner_and_refuse_probe_or_host_only() {
    use checklist_domain::browser_write::{command_method, owner_http_write_method};
    let mut cfg = config();
    cfg.probe_login = Some("Probe".into());
    let owner_h = headers();
    let mut probe_h = headers();
    probe_h.insert("x-checklist-verified-user", HeaderValue::from_static("Probe"));
    for path in ["/v1/queries/integration_list", "/v1/service", "/v1/owner/workspace", "/v1/backups/b1"] {
        let uri: Uri = path.parse().unwrap();
        assert_eq!(admission::read(&Method::GET, &uri, &owner_h, &cfg).err(), Some(StatusCode::FORBIDDEN));
    }
    cfg.allow_owner_writes = true;
    for path in ["/v1/queries/integration_list", "/v1/service", "/v1/owner/workspace", "/v1/backups/b1"] {
        let uri: Uri = path.parse().unwrap();
        assert!(admission::read(&Method::GET, &uri, &owner_h, &cfg).is_ok(), "{path}");
        assert_eq!(admission::read(&Method::GET, &uri, &probe_h, &cfg).err(), Some(StatusCode::FORBIDDEN), "{path}");
    }
    for ok in ["/v1/commands/task_create", "/v1/commands/project_create", "/v1/commands/media_decide"] {
        assert!(command_method(ok).is_some(), "{ok}");
    }
    for denied in ["/v1/commands/codex_thread_start", "/v1/commands/agent_message_send", "/v1/commands/t3_thread_start"] {
        assert!(command_method(denied).is_none(), "{denied}");
    }
    assert_eq!(owner_http_write_method("/v1/projects/p1/uploads"), Some(("upload_reserve", Some("p1"))));
    let mut up_h = headers();
    up_h.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
    up_h.insert("x-checklist-upload-token", HeaderValue::from_static("tok_valid_1234"));
    assert!(admission::owner_upload_put(&up_h, &cfg).is_ok());
    up_h.insert("x-checklist-verified-user", HeaderValue::from_static("Probe"));
    assert_eq!(admission::owner_upload_put(&up_h, &cfg), Err(StatusCode::FORBIDDEN));
}

#[tokio::test]
async fn gateway_signs_exact_private_challenge_and_returns_only_scoped_receipt() {
    let (gateway, state, run) = test_gateway().await;
    let headers = session_headers(&gateway).await;
    let invoke = || submit_write(&gateway, &headers);
    let refusal = invoke().await;
    assert_eq!(refusal.status(), StatusCode::FORBIDDEN);
    assert_eq!(refusal.headers()[header::CONTENT_TYPE], "application/json");
    assert_eq!(
        to_bytes(refusal.into_body(), 4096).await.unwrap().as_ref(),
        br#"{"error":{"code":"CAPABILITY_FORBIDDEN"}}"#
    );
    *state.status.lock().unwrap() = StatusCode::OK;
    let response = invoke().await;
    assert_eq!(response.status(), StatusCode::OK);
    let body: Value = wire::decode(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(body["proof_kind"], "browser_authelia_session");
    assert_eq!(body["result"]["project_id"], "fixture");
    assert!(body.get("challenge_id").is_none());
    *state.status.lock().unwrap() = StatusCode::UNAUTHORIZED;
    assert_eq!(invoke().await.status(), StatusCode::UNAUTHORIZED);
    *state.status.lock().unwrap() = StatusCode::OK;
    assert_eq!(invoke().await.status(), StatusCode::UNAUTHORIZED);
    run.abort();
}

#[tokio::test]
async fn gateway_refuses_a_challenge_for_different_arguments_before_submission() {
    let (gateway, state, run) = test_gateway().await;
    let headers = session_headers(&gateway).await;
    state.mismatched_digest.store(true, Ordering::Relaxed);
    assert_eq!(
        submit_write(&gateway, &headers).await.status(),
        StatusCode::BAD_GATEWAY
    );
    assert!(
        state.challenge.lock().unwrap().is_some(),
        "the mock issued a challenge and the write endpoint did not receive it"
    );
    run.abort();
}

async fn test_gateway() -> (Arc<crate::proxy::Gateway>, Arc<Mock>, JoinHandle<()>) {
    let mut config = config();
    config.allow_owner_writes = true;
    let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = socket.local_addr().unwrap();
    let api = crate::upstream::fixture(address);
    let server = Uuid::new_v4();
    let incarnation = Uuid::new_v4();
    let (identity, public) = crate::identity::Identity::fixture(&config, &api, server, incarnation);
    let state = Arc::new(Mock {
        issuer: config.issuer_id.clone(),
        origin: api.origin_text.clone(),
        public,
        server,
        incarnation,
        challenge: Mutex::new(None),
        status: Mutex::new(StatusCode::FORBIDDEN),
        mismatched_digest: AtomicBool::new(false),
    });
    let private = Router::new()
        .route(CHALLENGE_PATH, post(issue))
        .route(SEND, post(submit))
        .with_state(state.clone());
    let run = tokio::spawn(async move { axum::serve(socket, private).await.unwrap() });
    let gateway = Arc::new(
        crate::proxy::Gateway::new(config, EDGE.as_bytes().to_vec(), api, identity).unwrap(),
    );
    (gateway, state, run)
}

async fn session_headers(gateway: &Arc<crate::proxy::Gateway>) -> HeaderMap {
    let open = crate::proxy::dispatch(
        State(gateway.clone()),
        request(Method::GET, "/v1/web/session", headers(), Body::empty()),
    )
    .await;
    let (parts, body) = open.into_parts();
    assert_eq!(parts.status, StatusCode::OK);
    let session = parts.headers["x-checklist-set-session-token"]
        .to_str()
        .unwrap();
    let payload: Value = wire::decode(&to_bytes(body, 1024).await.unwrap()).unwrap();
    write_headers(session, payload["data"]["csrf_token"].as_str().unwrap())
}

async fn submit_write(gateway: &Arc<crate::proxy::Gateway>, headers: &HeaderMap) -> Response {
    let body = Body::from(r#"{"project_id":"fixture","args":{"task_id":"ticket","body":"test"}}"#);
    crate::proxy::dispatch(
        State(gateway.clone()),
        request(Method::POST, SEND, headers.clone(), body),
    )
    .await
}

fn write_headers(session: &str, csrf: &str) -> HeaderMap {
    let mut fields = headers();
    fields.insert(header::ORIGIN, HeaderValue::from_static(ORIGIN));
    fields.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    fields.insert(
        header::COOKIE,
        HeaderValue::from_str(&format!("__Host-checklist-session={session}")).unwrap(),
    );
    fields.insert("x-checklist-web-csrf", HeaderValue::from_str(csrf).unwrap());
    fields
}

fn request(method: Method, path: &str, fields: HeaderMap, body: Body) -> Request {
    let mut result = Request::builder()
        .method(method)
        .uri(path)
        .body(body)
        .unwrap();
    *result.headers_mut() = fields;
    result
}

struct Mock {
    issuer: String,
    origin: String,
    public: String,
    server: Uuid,
    incarnation: Uuid,
    challenge: Mutex<Option<Value>>,
    status: Mutex<StatusCode>,
    mismatched_digest: AtomicBool,
}

async fn issue(
    State(mock): State<Arc<Mock>>,
    headers: HeaderMap,
    Json(mut args): Json<Value>,
) -> Json<Value> {
    assert_eq!(args["method"], "message_send");
    assert_eq!(headers["authorization"], "Bearer fixture-browser-token");
    let session = headers["x-checklist-web-session"].as_bytes();
    let hash = digest::digest(&digest::SHA256, session);
    let session_hash: String = hash
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let challenge = Uuid::new_v4();
    let command = Uuid::new_v4();
    let expiry = time::OffsetDateTime::now_utc() + time::Duration::seconds(45);
    if mock.mismatched_digest.load(Ordering::Relaxed) {
        args["args"]["body"] = json!("different");
    }
    let payload_sha256 = Digest::command_payload(
        args["method"].as_str().unwrap(),
        args["project_id"].as_str(),
        &args["args"],
    )
    .unwrap();
    let envelope = json!({
        "v":1,"purpose":PROOF_PURPOSE,"server_id":mock.server,"incarnation":mock.incarnation,
        "origin":mock.origin,"issuer_id":mock.issuer,"issuer_generation":"1","grant_generation":"7",
        "challenge_id":challenge,"command_id":command,"login":LOGIN,"web_origin":ORIGIN,
        "session_binding_sha256":session_hash,"challenge_nonce":wire::random::<32>().unwrap(),
        "expires_at":expiry.format(&time::format_description::well_known::Rfc3339).unwrap(),
        "method":args["method"],"project_id":args["project_id"],"payload_sha256":payload_sha256
    });
    let reply = json!({
        "command_id":command,"challenge_id":challenge,"envelope":envelope,
        "command_admission":format!("v1.{}", wire::random::<32>().unwrap())
    });
    *mock.challenge.lock().unwrap() = Some(reply.clone());
    Json(reply)
}

async fn submit(
    State(mock): State<Arc<Mock>>,
    headers: HeaderMap,
    Json(args): Json<Value>,
) -> Response {
    let challenge = mock.challenge.lock().unwrap().take().unwrap();
    assert_eq!(
        headers["checklist-command-admission"],
        challenge["command_admission"].as_str().unwrap()
    );
    assert_eq!(
        headers["checklist-challenge-id"],
        challenge["challenge_id"].as_str().unwrap()
    );
    assert_eq!(args["command_id"], challenge["command_id"]);
    assert_eq!(args["args"]["body"], "test");
    let public = URL_SAFE_NO_PAD.decode(&mock.public).unwrap();
    let proof = URL_SAFE_NO_PAD
        .decode(headers["checklist-signature"].as_bytes())
        .unwrap();
    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, public)
        .verify(&serde_jcs::to_vec(&challenge["envelope"]).unwrap(), &proof)
        .unwrap();
    let status = *mock.status.lock().unwrap();
    if status != StatusCode::OK {
        return (
            status,
            Json(json!({"error":{"code":"CAPABILITY_FORBIDDEN","details":{"private":"example"}}})),
        )
            .into_response();
    }
    Json(json!({
        "command_id":args["command_id"],"status":"succeeded","proof_kind":"browser_authelia_session",
        "result":{"project_id":args["project_id"],"message_id":Uuid::new_v4(),"delivery_status":"history_only","deliveries":[]}
    })).into_response()
}
