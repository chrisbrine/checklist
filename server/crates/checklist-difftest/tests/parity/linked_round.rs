use crate::{assembly::Assembly, identity_fixture::PROJECT};
use checklist_store::identity::Credentials;
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};

pub(super) async fn linked_draft(server: &Assembly, ticket: &str) -> Value {
    let authoring: Value =
        serde_json::from_str(include_str!("../../fixtures/3Ga/scoped-authoring.json")).unwrap();
    let draft = authoring["steps"]
        .as_array()
        .unwrap()
        .iter()
        .find(|step| step["id"] == "draft")
        .unwrap();
    let kind = owner(server, "media_type_create", draft["params"].clone()).await;
    owner(
        server,
        "media_type_adopt",
        json!({"type_id":kind["id"],"expected_revision":kind["revision"],
            "type_revision_id":kind["draft_revision_id"],"observed_type_token":kind["observed_type_token"]}),
    )
    .await;
    owner(
        server,
        "media_round_create",
        json!({"task_id":ticket,"type_id":kind["id"],"title":"Synthetic linked media"}),
    )
    .await
}

pub(super) async fn round_state(server: &Assembly, round: &Value) -> String {
    sqlx::query_scalar(
        "SELECT state FROM checklist.media_records
         WHERE project_id=$1 AND id=$2 AND family='media_round'",
    )
    .bind(PROJECT)
    .bind(round["id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

pub(super) async fn owner(server: &Assembly, method: &str, args: Value) -> Value {
    let reply = server.owner_command(method, Some(PROJECT), &args).await;
    command_data(server, &server.db.owner, method, reply).await
}

pub(super) async fn command_data(
    server: &Assembly,
    caller: &Credentials,
    method: &str,
    reply: Response,
) -> Value {
    let (status, result) = server.terminal(caller, Some(PROJECT), reply).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{method}: {}",
        result["error"]["code"]
    );
    result["data"].clone()
}
