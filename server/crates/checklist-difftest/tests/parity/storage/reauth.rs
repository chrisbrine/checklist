use crate::assembly::{Assembly, json_response, send};
use reqwest::{Method, StatusCode, header};
use serde_json::json;

pub(super) async fn signed_owner_reauth_replaces_family_and_refuses_replay() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    let load = server
        .request(Method::POST, "/v1/auth/owner/reauth/challenge")
        .header(header::CONTENT_TYPE, "application/json")
        .body(json!({"issuer_id":owner.issuer_id}).to_string());
    let (headers, challenge) = json_response(load, StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let mut envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(challenge["data"].clone()).expect("exact reauth challenge");
    envelope.command_id = uuid::Uuid::new_v4();
    let finish = |key: &crate::identity_fixture::Key| {
        server
            .request(Method::POST, "/v1/auth/owner/reauth/finish")
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                json!({"issuer_id":owner.issuer_id,"challenge_id":envelope.challenge_id,
                "command_id":envelope.command_id,"signature":key.wire_signature(&envelope)})
                .to_string(),
            )
    };
    let invalid = send(finish(&crate::identity_fixture::Key::new())).await;
    assert!(matches!(
        invalid.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
    let (_, current) = json_response(finish(&server.db.owner_key), StatusCode::OK).await;
    assert_eq!(current["data"]["issuer_id"], owner.issuer_id);
    assert_eq!(
        current["data"]["issuer_generation"],
        owner.issuer_generation
    );
    let read = "/v1/workspace/bootstrap";
    check_renewed_family(&server, &current, read).await;
    let replay = send(finish(&server.db.owner_key)).await;
    assert!(
        !replay.status().is_success(),
        "a used reauth challenge was accepted again"
    );
    check_refresh_rotation(&server, &current, read).await;
}

async fn check_renewed_family(server: &Assembly, current: &serde_json::Value, read: &str) {
    let owner = &server.db.owner;
    let renewed = current["data"]["access_token"]
        .as_str()
        .expect("renewed owner access");
    assert!(matches!(
        send(server.get(read, owner)).await.status(),
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
    ));
    json_response(
        server.request(Method::GET, read).bearer_auth(renewed),
        StatusCode::OK,
    )
    .await;
}

async fn check_refresh_rotation(server: &Assembly, current: &serde_json::Value, read: &str) {
    let owner = &server.db.owner;
    let refresh = current["data"]["refresh_token"]
        .as_str()
        .expect("renewed refresh token");
    let (_, challenge) = json_response(
        server
            .request(Method::POST, "/v1/auth/token/challenge")
            .bearer_auth(refresh),
        StatusCode::OK,
    )
    .await;
    let mut envelope: checklist_domain::identity::Envelope =
        serde_json::from_value(challenge["data"].clone()).unwrap();
    envelope.command_id = uuid::Uuid::new_v4();
    let refresh_request = || {
        server
            .request(Method::POST, "/v1/auth/token/refresh")
            .bearer_auth(refresh)
            .header(header::CONTENT_TYPE, "application/json")
            .body(
                json!({"challenge_id":envelope.challenge_id,"command_id":envelope.command_id,
            "signature":server.db.owner_key.wire_signature(&envelope)})
                .to_string(),
            )
    };
    let (_, renewed) = json_response(refresh_request(), StatusCode::OK).await;
    assert_eq!(renewed["data"]["issuer_id"], owner.issuer_id);
    let issued = renewed["data"]["access_token"]
        .as_str()
        .expect("rotated owner access");
    json_response(
        server.request(Method::GET, read).bearer_auth(issued),
        StatusCode::OK,
    )
    .await;
    assert_eq!(
        send(refresh_request()).await.status(),
        StatusCode::UNAUTHORIZED
    );
    assert!(
        matches!(
            send(server.request(Method::GET, read).bearer_auth(issued))
                .await
                .status(),
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN
        ),
        "refresh replay must fence the rotated family"
    );
}
