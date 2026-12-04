use crate::assembly::{
    Assembly, json_response,
    operation_wait::{ROUTE, error_code},
    response_json,
};
use reqwest::{Response, StatusCode};
use serde_json::Value;

pub(crate) async fn operation_result(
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
    let owner = &server.db.owner;
    let result = server.wait_for_terminal(owner, project, &body).await;
    assert!(
        result["error"].is_null(),
        "{ROUTE}: {}",
        error_code(&result)
    );
    let id = body["command_id"].as_str().unwrap();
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
