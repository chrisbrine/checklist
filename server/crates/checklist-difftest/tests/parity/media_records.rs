use crate::assembly::Assembly;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) async fn canceled_round(
    server: &Assembly,
    project: &str,
    title: &str,
    args: &Value,
) -> Value {
    let draft = draft_round(server, project, title, args).await;
    let result = scoped_owner_data(server, project, "media_round_cancel", &json!({
        "round_id":id(&draft),"expected_revision":draft["revision"],"reason":"Synthetic terminal round.",
    })).await;
    assert_eq!(result["state"], "canceled");
    result
}

pub(super) async fn draft_round(
    server: &Assembly,
    project: &str,
    title: &str,
    args: &Value,
) -> Value {
    let draft = scoped_owner_data(server, project, "media_type_create", args).await;
    scoped_owner_data(server, project, "media_type_adopt", &json!({
        "type_id":id(&draft),"expected_revision":draft["revision"],
        "type_revision_id":draft["draft_revision_id"],"observed_type_token":draft["observed_type_token"],
    })).await;
    scoped_owner_data(
        server,
        project,
        "media_round_create",
        &json!({
            "type_id":id(&draft),"title":title,
        }),
    )
    .await
}

pub(super) async fn scoped_owner_data(
    server: &Assembly,
    project: &str,
    method: &str,
    args: &Value,
) -> Value {
    let response = server.owner_command(method, Some(project), args).await;
    let (status, result) = server
        .terminal(&server.db.owner, Some(project), response)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{method}: {}",
        result["error"]["code"]
    );
    result["data"].clone()
}

pub(super) fn id(value: &Value) -> &str {
    value["id"].as_str().expect("fixture record ID")
}
