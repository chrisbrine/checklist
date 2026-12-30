use super::media_records::{canceled_round, draft_round, id, scoped_owner_data};
use super::tickets::{queued_ticket, seed_project};
use crate::{
    assembly::{Assembly, binding, json_response, response_json, send},
    identity_fixture::{OTHER_PROJECT, PROJECT},
};
use checklist_store_identity::Credentials;
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};

const AUTHORING: &str = include_str!("../../fixtures/3Ga/scoped-authoring.json");
const INTAKE: &str = include_str!("../../fixtures/3Gb/intake.json");
const DECISIONS: &str = include_str!("../../fixtures/3Gc/scenarios.json");
const CAPS: &[&str] = &[
    "media_type_get",
    "media_type_list",
    "media_type_create",
    "media_round_create",
    "media_round_get",
    "media_intake_preview",
    "media_intake_get",
    "media_intake_revise",
    "media_intake_confirm",
    "media_intake_capture",
    "media_round_publish",
];

mod authoring;
mod deletion;
mod frozen;
mod results;
mod selected;
mod snapshot;

async fn start_media_server() -> (Assembly, Value) {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let authoring: Value = serde_json::from_str(AUTHORING).unwrap();
    (server, authoring)
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires two live project deletion operations on the assembled worker"
)]
async fn two_projects_reach_their_own_round_deletion_receipts() {
    deletion::run().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the deferred media page save and project removal fence"
)]
async fn deferred_snapshot_save_rejects_an_advanced_removal_fence() {
    snapshot::run().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires signed media decisions and ordinary ticket message routing"
)]
async fn linked_media_results_follow_each_ticket_and_send_only_changes() {
    results::run().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled ordinary/document media routes"
)]
async fn authoring_draft_scope_etag_and_exact_immutable_candidate() {
    authoring::run().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled media authoring, intake and decision routes"
)]
async fn frozen_intake_refuses_unconfirmed_selection_then_publishes_exact_owner_choice() {
    frozen::run().await;
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires verified selected-file intake through the assembled storage worker"
)]
async fn selected_media_intake_reads_the_existing_garage_bytes() {
    selected::run().await;
}

async fn agent(server: &Assembly, caller: &Credentials, method: &str, args: &Value) -> Response {
    let admission = server.mint(caller).await;
    send(server.command(method, Some(PROJECT), args, caller, &admission)).await
}

async fn owner_data(server: &Assembly, method: &str, args: &Value) -> Value {
    scoped_owner_data(server, PROJECT, method, args).await
}

async fn queued_data(server: &Assembly, caller: &Credentials, response: Response) -> Value {
    let (status, result) = server.terminal(caller, Some(PROJECT), response).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "queued media result: {}",
        result["error"]["code"].as_str().unwrap_or("no-code")
    );
    result["data"].clone()
}

async fn queued_failure(server: &Assembly, caller: &Credentials, response: Response, code: &Value) {
    let (status, result) = server.terminal(caller, Some(PROJECT), response).await;
    assert!(!status.is_success());
    assert_eq!(&result["error"]["code"], code);
}

async fn failure(response: Response, code: &Value) {
    assert!(!response.status().is_success());
    let value: Value = serde_json::from_slice(&response.bytes().await.unwrap()).unwrap();
    assert_eq!(&value["error"]["code"], code);
}

fn step<'a>(fixture: &'a Value, name: &str) -> &'a Value {
    fixture["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == name)
        .expect("paired media fixture step")
}

async fn queued_owner_data(server: &Assembly, method: &str, args: &Value) -> Value {
    let reply = server.owner_command(method, Some(PROJECT), args).await;
    queued_data(server, &server.db.owner, reply).await
}

async fn create_type(server: &Assembly, authoring: &Value) -> Value {
    queued_owner_data(
        server,
        "media_type_create",
        &step(authoring, "draft")["params"],
    )
    .await
}

async fn adopt_type(server: &Assembly, draft: &Value) -> Value {
    let args = json!({
        "type_id":id(draft),"expected_revision":draft["revision"],
        "type_revision_id":draft["draft_revision_id"],"observed_type_token":draft["observed_type_token"],
    });
    queued_owner_data(server, "media_type_adopt", &args).await
}

async fn create_round(server: &Assembly, type_id: &str, title: &str) -> Value {
    let args = json!({"type_id":type_id,"title":title});
    queued_owner_data(server, "media_round_create", &args).await
}
