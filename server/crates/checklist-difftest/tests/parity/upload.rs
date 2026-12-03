use crate::{
    assembly::{Assembly, json_response, response_json, send, sign},
    identity_fixture::PROJECT,
};
use checklist_domain::identity::Digest;
use reqwest::{Method, RequestBuilder, Response, StatusCode, header};
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn upload(
    server: &Assembly,
    ticket: Option<&str>,
    name: &str,
    kind: &str,
    bytes: &[u8],
) -> Value {
    let args = json!({
        "task_id":ticket,"kind":kind,"name":name,
        "size":bytes.len(),"sha256":Digest::hash(bytes),
    });
    publish_upload(server, args, bytes).await
}

pub(super) async fn publish_upload(server: &Assembly, args: Value, bytes: &[u8]) -> Value {
    let reserve = signed_at(
        server,
        "upload_reserve",
        &format!("/v1/projects/{PROJECT}/uploads"),
        &args,
        args.clone(),
    )
    .await;
    let (headers, reserve) = response_json(reserve, StatusCode::OK).await;
    assert_eq!(headers[header::CACHE_CONTROL], "no-store");
    let reserved = &reserve["data"];
    let upload = reserved["upload_id"].as_str().expect("staged upload ID");
    let transfer = &reserved["transfer"];
    let put = send(app_transfer(server.transfer(Method::PUT, transfer)).body(bytes.to_vec())).await;
    assert_eq!(
        put.status(),
        StatusCode::OK,
        "app-shaped Garage staging PUT"
    );
    assert_eq!(put.headers()[header::CACHE_CONTROL], "no-store");
    let _ = crate::assembly::response_bytes(put).await;
    let upload_id = uuid::Uuid::parse_str(upload).expect("staged upload UUID");
    // The success response can reach the client before the edge records the
    // end of both hops. Publication must follow that durable transfer boundary.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let ended: bool = sqlx::query_scalar(
                "SELECT count(*)=1 AND COALESCE(bool_and(a.finished_at IS NOT NULL),false)
                 FROM checklist.transfer_grants g JOIN checklist.transfer_admissions a ON a.grant_id=g.id
                 WHERE g.upload_id=$1 AND g.method='PUT'",
            )
            .bind(upload_id)
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
            if ended {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the staged PUT reached its durable transfer end");
    let commit = signed_at(
        server,
        "upload_commit",
        &format!("/v1/projects/{PROJECT}/uploads/{upload}/commit"),
        &json!({"upload_id":upload}),
        json!({}),
    )
    .await;
    let result = operation_result(server, commit, Some(PROJECT)).await;
    assert_eq!(result["data"]["state"], "published");
    assert_eq!(result["data"]["upload_id"], upload);
    assert_eq!(result["data"]["object_id"], reserved["object_id"]);
    assert!(result["data"].get("transfer").is_none());
    result["data"].clone()
}

pub(super) fn app_transfer(request: RequestBuilder) -> RequestBuilder {
    request
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::ACCEPT_ENCODING, "identity")
        .header(header::ACCEPT, "*/*")
        .header(header::ACCEPT_LANGUAGE, "en-CA,en;q=0.9")
        .header(header::USER_AGENT, "ChecklistApp/fixture")
        .header(header::CONNECTION, "keep-alive")
}

pub(super) async fn signed_at(
    server: &Assembly,
    method: &str,
    path: &str,
    logical: &Value,
    body: Value,
) -> Response {
    let owner = &server.db.owner;
    let admission = server.mint(owner).await;
    let envelope = server
        .owner_headers(method, Some(PROJECT), logical, &admission)
        .await;
    let request = server
        .request(Method::POST, path)
        .bearer_auth(&owner.access_token)
        .header("Checklist-Command-Id", admission.id.to_string())
        .header("Checklist-Command-Admission", &admission.proof)
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.to_string());
    send(sign(request, owner, &envelope, &server.db.owner_key)).await
}

pub(super) async fn operation_result(
    server: &Assembly,
    reply: Response,
    project: Option<&str>,
) -> Value {
    let status = reply.status();
    let path = reply.url().path().to_owned();
    let (_, body) = response_json(reply, status).await;
    assert!(
        matches!(status, StatusCode::OK | StatusCode::ACCEPTED),
        "{path}: command returned {status} {}",
        body["error"]["code"].as_str().unwrap_or("no-code")
    );
    if status == StatusCode::OK {
        return body;
    }
    let operation = body["operation_id"]
        .as_str()
        .expect("accepted operation ID");
    let id = body["command_id"].as_str().expect("accepted command ID");
    let owner = &server.db.owner;
    let result = server.wait_operation(owner, operation, project, "20").await;
    assert_eq!(
        result["wait"]["finished"], true,
        "operation did not finish before the wait deadline"
    );
    assert!(
        result["error"].is_null(),
        "operation returned a domain error: {}",
        result["error"]["code"].as_str().unwrap_or("no-code")
    );
    let (_, receipt) = json_response(
        server.get(&format!("/v1/commands/{id}"), owner),
        StatusCode::OK,
    )
    .await;
    assert_eq!(receipt["command_id"], id);
    assert!(
        receipt["error"].is_null(),
        "command receipt carries a failure"
    );
    receipt
}
