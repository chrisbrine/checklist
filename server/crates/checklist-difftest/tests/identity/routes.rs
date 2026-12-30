use super::fixtures::*;
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_domain::identity::{
    EnrollmentPurpose, Envelope, KeyPurpose, Permission, encode_secret,
};
use serde_json::{Value, json};
use uuid::Uuid;

#[checklist_test_pg::pg_test]
async fn http_identity_routes_use_closed_input_and_no_store() {
    let f = Fixture::new().await;
    let key = Key::new();
    let (base, client, task) = serve(&f).await;

    let (command_id, admission) = mint_owner_command(&f, &base, &client).await;
    let (approval_id, code) =
        approve_machine_on_http(&f, &base, &client, &key, command_id, &admission).await;
    let envelope = machine_pair_challenge(&base, &client, &key, approval_id, &code).await;
    finish_machine_pair(&base, &client, &key, approval_id, &code, &envelope).await;
    assert_private_identity_routes(&f, &base, &client).await;
    assert_owner_http_reauthentication(&f, &base, &client, &key).await;
    task.abort();
    let _ = task.await;
}

async fn mint_owner_command(f: &Fixture, base: &str, client: &reqwest::Client) -> (Uuid, String) {
    let mint = client
        .post(format!("{base}/v1/command-admissions"))
        .bearer_auth(&f.owner.access_token)
        .send()
        .await
        .expect("mint route");
    assert_eq!(mint.status(), 200);
    assert_eq!(
        mint.headers()
            .get("cache-control")
            .expect("cache directive"),
        "no-store"
    );
    let mint: Value =
        serde_json::from_slice(&mint.bytes().await.expect("mint payload")).expect("mint JSON");
    let command_id: Uuid = serde_json::from_value(mint["command_id"].clone()).expect("minted UUID");
    let admission = mint["command_admission"]
        .as_str()
        .expect("minted admission proof");
    (command_id, admission.to_owned())
}

async fn approve_machine_on_http(
    f: &Fixture,
    base: &str,
    client: &reqwest::Client,
    key: &Key,
    command_id: Uuid,
    admission: &str,
) -> (Uuid, String) {
    let method = "POST /v1/auth/machines/enrollments";
    let target = key.target(MACHINE_ID, KeyPurpose::MachineAttestation);
    let args = json!({
        "purpose":EnrollmentPurpose::MachineEnroll,"target":target,
        "machine":machine_approval(Permission::Write),
    });
    let response = client
        .post(format!("{base}/v1/auth/owner/challenges"))
        .bearer_auth(&f.owner.access_token)
        .body(
            json!({
                "method":method,"project_id":null,"command_id":command_id,
                "payload_sha256":command_digest(method, None, &args),
            })
            .to_string(),
        )
        .send()
        .await
        .expect("owner challenge route");
    assert_eq!(response.status(), 200);
    let value: Value =
        serde_json::from_slice(&response.bytes().await.expect("owner challenge payload"))
            .expect("owner challenge JSON");
    let envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(value["data"].clone()).expect("owner challenge envelope");
    let reply = client
        .post(format!("{base}/v1/auth/machines/enrollments"))
        .bearer_auth(&f.owner.access_token)
        .header("Checklist-Device-Id", &f.owner.issuer_id)
        .header("Checklist-Challenge-Id", envelope.challenge_id.to_string())
        .header(
            "Checklist-Signature",
            encode_secret(f.owner_key.sign(&envelope).as_bytes()),
        )
        .header("Checklist-Command-Id", command_id.to_string())
        .header("Checklist-Command-Admission", admission)
        .body(args.to_string())
        .send()
        .await
        .expect("signed machine approval route");
    assert_eq!(reply.status(), 200);
    assert_eq!(
        reply
            .headers()
            .get("cache-control")
            .expect("cache directive"),
        "no-store"
    );
    let value: Value = serde_json::from_slice(&reply.bytes().await.expect("approval payload"))
        .expect("approval JSON");
    let approval_id: Uuid =
        serde_json::from_value(value["data"]["approval_id"].clone()).expect("approval ID");
    let code = value["data"]["code"].as_str().expect("one-use code");
    (approval_id, code.to_owned())
}

async fn machine_pair_challenge(
    base: &str,
    client: &reqwest::Client,
    key: &Key,
    approval_id: Uuid,
    code: &str,
) -> Envelope {
    let challenge_path = format!("{base}/v1/auth/machines/pair/challenge");
    let dup = client
        .post(&challenge_path)
        .body(r#"{"approval_id":"unused","code":{"a":1,"\u0061":2},"public_key":"unused"}"#)
        .send()
        .await
        .expect("request with duplicate nested keys");
    assert_eq!(dup.status(), 400);
    assert_eq!(
        dup.headers().get("cache-control").expect("cache directive"),
        "no-store"
    );
    let response = client
        .post(&challenge_path)
        .body(
            json!({
                "approval_id": approval_id, "code":code, "public_key":key.public(),
            })
            .to_string(),
        )
        .send()
        .await
        .expect("machine pair challenge route");
    assert_eq!(response.status(), 200);
    assert_eq!(
        response
            .headers()
            .get("cache-control")
            .expect("cache directive"),
        "no-store"
    );
    let data: Value = serde_json::from_slice(&response.bytes().await.expect("challenge data"))
        .expect("challenge JSON");
    let mut signed = data.get("data").expect("data field").clone();
    signed
        .as_object_mut()
        .expect("envelope")
        .remove("approval_id");
    let command_id = Uuid::new_v4();
    signed["command_id"] = json!(command_id);
    serde_json::from_value(signed).expect("closed HTTP challenge envelope")
}

async fn finish_machine_pair(
    base: &str,
    client: &reqwest::Client,
    key: &Key,
    approval_id: Uuid,
    code: &str,
    envelope: &Envelope,
) {
    let result = client
        .post(format!("{base}/v1/auth/machines/pair"))
        .body(
            json!({
                "approval_id": approval_id, "code":code, "public_key":key.public(),
                "challenge_id": envelope.challenge_id, "command_id":envelope.command_id,
                "signature":key.wire_signature(envelope),
            })
            .to_string(),
        )
        .send()
        .await
        .expect("machine pairing finish route");
    assert_eq!(result.status(), 200);
    assert_eq!(
        result
            .headers()
            .get("cache-control")
            .expect("cache directive"),
        "no-store"
    );
}

async fn assert_private_identity_routes(f: &Fixture, base: &str, client: &reqwest::Client) {
    let forbidden = client
        .post(format!("{base}/v1/auth/owner/recovery"))
        .send()
        .await
        .expect("operator path absent");
    assert_eq!(forbidden.status(), 404);
    let missing = client
        .post(format!("{base}/v1/command-admissions"))
        .send()
        .await
        .expect("no bearer");
    assert_eq!(missing.status(), 401);
    sqlx::query("UPDATE checklist.auth_tokens SET expires_at=clock_timestamp()-interval '1 second' WHERE issuer_id=$1 AND kind='access'")
        .bind(OWNER_ID).execute(&f.pool).await.expect("expire the synthetic owner access token");
    let checkouts = f.checkouts();
    let expired = client
        .post(format!("{base}/v1/command-admissions"))
        .bearer_auth(&f.owner.access_token)
        .send()
        .await
        .expect("expired bearer");
    assert_eq!(expired.status(), 401);
    assert_eq!(f.checkouts() - checkouts, 1, "expired access refusal");
}

async fn assert_owner_http_reauthentication(
    f: &Fixture,
    base: &str,
    client: &reqwest::Client,
    key: &Key,
) {
    let challenge = client
        .post(format!("{base}/v1/auth/owner/reauth/challenge"))
        .body(json!({"issuer_id": OWNER_ID}).to_string())
        .send()
        .await
        .expect("reauthentication needs no bearer");
    assert_eq!(challenge.status(), 200);
    let payload: Value =
        serde_json::from_slice(&challenge.bytes().await.expect("reauthentication payload"))
            .expect("reauthentication JSON");
    let mut envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(payload["data"].clone()).expect("reauthentication proof");
    assert_eq!(envelope.purpose, "owner_reauth");
    envelope.command_id = Uuid::new_v4();
    let reauth = |signer: &Key| {
        client
            .post(format!("{base}/v1/auth/owner/reauth/finish"))
            .body(
                json!({
                    "issuer_id": OWNER_ID,
                    "challenge_id": envelope.challenge_id,
                    "command_id": envelope.command_id,
                    "signature": signer.wire_signature(&envelope),
                })
                .to_string(),
            )
    };
    let denied = reauth(key)
        .send()
        .await
        .expect("wrong reauthentication signature");
    assert_eq!(denied.status(), 403);
    let issued = reauth(&f.owner_key)
        .send()
        .await
        .expect("reauthenticated owner");
    assert_eq!(issued.status(), 200);
    assert_eq!(
        issued
            .headers()
            .get("cache-control")
            .expect("cache directive"),
        "no-store"
    );
}

#[checklist_test_pg::pg_test]
async fn http_refresh_classifies_the_first_credential_check() {
    let f = Fixture::new().await;
    let (base, client, task) = serve(&f).await;
    let refresh = &f.owner.refresh_token;
    let mut envelope = f
        .service
        .refresh_challenge(refresh)
        .await
        .expect("refresh challenge")
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let wrong_key = Key::new();
    let request = client
        .post(format!("{base}/v1/auth/token/refresh"))
        .bearer_auth(refresh)
        .body(
            json!({
                "challenge_id": envelope.challenge_id,
                "command_id": envelope.command_id,
                "signature": wrong_key.wire_signature(&envelope),
            })
            .to_string(),
        );
    let checkouts = f.checkouts();
    let denied = request.send().await.expect("rejected refresh proof");
    assert_eq!(denied.status(), 403);
    assert_eq!(f.checkouts() - checkouts, 1, "refresh proof refusal");

    sqlx::query(
        "UPDATE checklist.auth_tokens SET expires_at=clock_timestamp()-interval '1 second'
         WHERE issuer_id=$1 AND kind='refresh'",
    )
    .bind(OWNER_ID)
    .execute(&f.pool)
    .await
    .expect("expire the synthetic refresh credential");
    let checkouts = f.checkouts();
    let expired = client
        .post(format!("{base}/v1/auth/token/challenge"))
        .bearer_auth(refresh)
        .send()
        .await
        .expect("expired refresh credential");
    assert_eq!(expired.status(), 401);
    assert_eq!(f.checkouts() - checkouts, 1, "expired refresh refusal");
    task.abort();
    let _ = task.await;
}

async fn serve(f: &Fixture) -> (String, reqwest::Client, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("test-only loopback listener");
    let base = format!("http://{}", listener.local_addr().expect("test listener"));
    let router = checklist_api_identity::identity::router(f.service.clone(), json_projection, |name| {
        matches!(
            name,
            "settings_read" | "settings_write" | "human_request_answer"
        )
    });
    let task = tokio::spawn(async move {
        axum::serve(listener, router)
            .await
            .expect("loopback routes");
    });
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .expect("test client");
    (base, client, task)
}

fn json_projection(_: &Extensions, value: &Value) -> Response {
    Json(value).into_response()
}
