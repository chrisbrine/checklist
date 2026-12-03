use crate::{
    assembly::{Assembly, json_response, send},
    identity_fixture::PROJECT,
};
use checklist_store::identity::Credentials;
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};

pub(super) const CAPS: &[&str] = &[
    "settings_read",
    "task_get",
    "task_context",
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_takeover",
    "work_submit",
    "review_record",
    "review_context",
    "review_evidence_add",
    "triage_create",
    "triage_transition",
    "triage_list",
    "triage_orchestrate",
    "group_membership",
    "message_send",
    "message_ack",
    "message_delivery_list",
    "session_inbox",
];

pub(super) async fn worker_intent(
    server: &Assembly,
    caller: &Credentials,
    method: &str,
    args: &Value,
) -> Response {
    let admission = server.mint(caller).await;
    send(server.command(method, Some(PROJECT), args, caller, &admission)).await
}

pub(super) async fn data(reply: Response, step: &str) -> Value {
    let (status, body) = wire(reply).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{step}: {}",
        body["error"]["code"].as_str().unwrap_or("no-code")
    );
    body["data"].clone()
}

pub(super) async fn wire(reply: Response) -> (StatusCode, Value) {
    let status = reply.status();
    let body = serde_json::from_slice(&reply.bytes().await.expect("fixture response body"))
        .expect("JSON fixture response");
    (status, body)
}

pub(super) fn claim_args(ticket: &str, revision: i64) -> Value {
    json!({"task_id":ticket,"expected_revision":revision})
}

pub(super) fn claim_authority(claim: &Value) -> Value {
    let id = claim["id"].as_str().expect("claim attempt");
    let token = claim["claim_token"].as_str().expect("active claim token");
    json!({"attempt_id":id,"claim_token":token})
}

pub(super) async fn status(server: &Assembly, ticket: &str) -> String {
    let (_, result) = json_response(
        server.get(
            &format!("/v1/projects/{PROJECT}/tickets/{ticket}"),
            &server.db.owner,
        ),
        StatusCode::OK,
    )
    .await;
    result["data"]["status_category"]
        .as_str()
        .unwrap()
        .to_owned()
}
