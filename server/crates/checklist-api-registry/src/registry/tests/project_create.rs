//! CL-585: an enrolled worker creates a project through MCP without owner proof.

use super::*;

const NAME: &str = "MCP created project";

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let creator = fixture.agent("core-a-creator", "worker", &["full"]).await;
    let reader = fixture
        .agent("core-a-reader", "worker", &["project_list"])
        .await;
    check_catalog(&fixture, &creator, &reader).await;
    check_resolve(&fixture, &creator).await;
    check_create(&fixture, &creator, &reader).await;
}

/// A full worker lists project_create without project_id or root_path; a reader does not.
async fn check_catalog(fixture: &Fixture, creator: &str, reader: &str) {
    let tool = listed(fixture, creator, "project_create").await.unwrap();
    let fields = tool["inputSchema"]["properties"].as_object().unwrap();
    assert!(fields.contains_key("name"));
    assert!(!fields.contains_key("project_id"));
    assert!(!fields.contains_key("root_path"));
    // The server limits are UTF-8 bytes, which JSON Schema cannot count.
    assert!(fields["name"]["maxLength"].is_null() && fields["icon"]["maxLength"].is_null());
    assert!(
        fields["name"]["description"]
            .as_str()
            .unwrap()
            .contains("200 bytes")
    );
    assert_eq!(fields["key_prefix"]["maxLength"], 12);
    assert!(listed(fixture, reader, "project_create").await.is_none());
}

/// The published project_resolve schema lists no workspace_path, which the server refuses.
async fn check_resolve(fixture: &Fixture, creator: &str) {
    let resolve = listed(fixture, creator, "project_resolve").await.unwrap();
    assert!(resolve["inputSchema"]["properties"]["workspace_path"].is_null());
    let args = json!({"workspace_path":"/x"});
    let refused = fixture
        .call(creator, "project_resolve", args, JSON, "")
        .await;
    assert_eq!(refused["error"]["code"], "INVALID_INPUT", "{refused}");
}

async fn check_create(fixture: &Fixture, creator: &str, reader: &str) {
    let created = create(fixture, creator).await;
    assert_eq!(created["command_outcome"], "succeeded", "{created}");
    assert_eq!(created["data"]["name"], NAME, "{created}");
    // This synthetic binding has no container all-projects grant.
    assert_eq!(created["data"]["caller_access"], false, "{created}");
    // root_path is not a declared MCP argument, so the call fails before dispatch.
    let rooted = json!({"name":NAME,"root_path":"/workspaces/x","command_id":Uuid::new_v4()});
    let refused = fixture
        .call(creator, "project_create", rooted, JSON, "")
        .await;
    assert_eq!(refused["error"]["code"], "INVALID_INPUT", "{refused}");
    // A caller without a container binding never adopts: a repeat makes its own project.
    let again = create(fixture, creator).await;
    assert_ne!(again["data"]["id"], created["data"]["id"], "{again}");
    assert!(again["data"]["adopted"].is_null(), "{again}");
    let denied = create(fixture, reader).await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN", "{denied}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM checklist.projects WHERE name=$1")
        .bind(NAME)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(count, 2);
}

async fn listed(fixture: &Fixture, token: &str, name: &str) -> Option<Value> {
    let list = fixture
        .rpc(token, "tools/list", None, Value::Null, (JSON, ""))
        .await;
    let tools = list["result"]["tools"].as_array().unwrap();
    tools.iter().find(|tool| tool["name"] == name).cloned()
}

async fn create(fixture: &Fixture, token: &str) -> Value {
    let args = json!({"name":NAME,"key_prefix":"MCP"});
    let (reply, _) = fixture
        .admitted_call(token, "project_create", args, (JSON, ""))
        .await;
    reply
}
