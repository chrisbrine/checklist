use super::{Fixture, Http, Key, LOGIN, ORIGIN, StatusCode, Value, approve, json};
use checklist_domain::identity::{Envelope, encode_secret};

pub(super) async fn assert_http_pair_and_refresh(f: &Fixture, http: &Http) {
    let issuer = uuid::Uuid::new_v4().to_string();
    let key = Key::new();
    let approved = approve(f, &issuer, &key).await;
    let session = encode_secret(&[9; 16]);
    let paired = http_pair(http, &approved, &issuer, &key, &session).await;
    let refreshed = http_refresh(http, &paired, &key).await;
    assert_ne!(refreshed["access_token"], paired["access_token"]);
    assert_ne!(refreshed["refresh_token"], paired["refresh_token"]);
    let stale = http
        .gateway
        .get(format!("{}/v1/projects", http.url))
        .bearer_auth(paired["access_token"].as_str().unwrap())
        .header("X-Checklist-Web-User", LOGIN)
        .header("X-Checklist-Web-Origin", ORIGIN)
        .header("X-Checklist-Web-Session", &session)
        .send()
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::UNAUTHORIZED);
    let current = http
        .gateway
        .get(format!("{}/v1/projects", http.url))
        .bearer_auth(refreshed["access_token"].as_str().unwrap())
        .header("X-Checklist-Web-User", LOGIN)
        .header("X-Checklist-Web-Origin", ORIGIN)
        .header("X-Checklist-Web-Session", &session)
        .send()
        .await
        .unwrap();
    assert_eq!(current.status(), StatusCode::OK);
}

async fn http_pair(
    http: &Http,
    approved: &checklist_store_runtime::identity::ApprovedEnrollment,
    issuer: &str,
    key: &Key,
    session: &str,
) -> Value {
    let input = json!({
        "approval_id": approved.approval_id,
        "code": approved.code,
        "issuer_id": issuer,
        "public_key": key.public(),
    });
    let challenge = http_auth_post(
        http,
        "/v1/auth/browser/pair/challenge",
        None,
        Some(&input),
        session,
    )
    .await;
    assert_eq!(challenge["approval_id"], json!(approved.approval_id));
    let mut envelope: Envelope = serde_json::from_value(strip_approval(&challenge)).unwrap();
    envelope.command_id = uuid::Uuid::new_v4();
    let mut finish = input;
    finish["challenge_id"] = json!(envelope.challenge_id);
    finish["command_id"] = json!(envelope.command_id);
    finish["signature"] = json!(key.sign(&envelope));
    let creds = http_auth_post(
        http,
        "/v1/auth/browser/pair/finish",
        None,
        Some(&finish),
        session,
    )
    .await;
    assert_eq!(creds["audience"], "browser");
    assert_eq!(creds["issuer_generation"], "1");
    assert_eq!(creds["issuer_id"], issuer);
    creds
}

async fn http_refresh(http: &Http, paired: &Value, key: &Key) -> Value {
    let refresh = paired["refresh_token"].as_str().unwrap();
    let session = encode_secret(&[10; 16]);
    let challenge = http_auth_post(
        http,
        "/v1/auth/browser/token/challenge",
        Some(refresh),
        None,
        &session,
    )
    .await;
    assert!(challenge.get("approval_id").is_none());
    let mut envelope: Envelope = serde_json::from_value(challenge).unwrap();
    envelope.command_id = uuid::Uuid::new_v4();
    let proof = json!({
        "challenge_id": envelope.challenge_id,
        "command_id": envelope.command_id,
        "signature": key.sign(&envelope),
    });
    http_auth_post(
        http,
        "/v1/auth/browser/token/refresh",
        Some(refresh),
        Some(&proof),
        &session,
    )
    .await
}

async fn http_auth_post(
    http: &Http,
    path: &str,
    bearer: Option<&str>,
    payload: Option<&Value>,
    session: &str,
) -> Value {
    let mut request = http
        .gateway
        .post(format!("{}{path}", http.url))
        .header("X-Checklist-Web-User", LOGIN)
        .header("X-Checklist-Web-Origin", ORIGIN)
        .header("X-Checklist-Web-Session", session);
    if let Some(token) = bearer {
        request = request.bearer_auth(token);
    }
    if let Some(payload) = payload {
        request = request
            .header("content-type", "application/json")
            .body(payload.to_string());
    }
    let response = request.send().await.unwrap();
    assert_eq!(response.status(), StatusCode::OK, "POST {path}");
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    serde_json::from_slice(&response.bytes().await.unwrap()).unwrap()
}

fn strip_approval(value: &Value) -> Value {
    let mut map = value.as_object().unwrap().clone();
    map.remove("approval_id");
    Value::Object(map)
}
