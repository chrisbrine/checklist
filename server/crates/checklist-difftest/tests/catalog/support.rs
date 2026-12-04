use crate::{
    assembly::{self, Assembly, json_response},
    identity_fixture::PROJECT,
};
use checklist_client::commands::mcp::PROTOCOL;
use checklist_store_identity::Credentials;
use reqwest::{Method, RequestBuilder, StatusCode, header};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(super) async fn catalog_ticket(server: &Assembly, label: &str) -> Value {
    let epic = catalog_epic(server, label).await;
    let task = server
        .owner_command(
            "task_create",
            Some(PROJECT),
            &json!({
                "title":label, "epic_id":epic,
            }),
        )
        .await;
    let (_, task) = assembly::response_json(task, StatusCode::OK).await;
    assert!(task["data"]["id"].is_string());
    task["data"]["id"].clone()
}

pub(super) async fn catalog_epic(server: &Assembly, label: &str) -> Value {
    // Identity fixtures seed project grants without creating project taxonomy.
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'catalog-queued',1,'Queued','queued',1)",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .expect("seed the catalog project's default queued status");
    let epic = server
        .owner_command("epic_create", Some(PROJECT), &json!({"name":label}))
        .await;
    let (_, epic) = assembly::response_json(epic, StatusCode::OK).await;
    assert!(epic["data"]["id"].is_string());
    epic["data"]["id"].clone()
}

pub(super) async fn catalog_tool(
    server: &Assembly,
    caller: &Credentials,
    tool: &str,
    arguments: Value,
) -> Value {
    let (_, reply) = json_response(
        modern(
            server,
            &caller.access_token,
            "tools/call",
            json!({"name":tool,"arguments":arguments}),
        )
        .header("Mcp-Name", tool),
        StatusCode::OK,
    )
    .await;
    reply
}

pub(super) fn rpc(id: u32, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

pub(super) fn modern(
    server: &Assembly,
    bearer: &str,
    method: &str,
    mut params: Value,
) -> RequestBuilder {
    params["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!(PROTOCOL);
    params["_meta"]["io.modelcontextprotocol/clientInfo"] =
        json!({"name":"checklist-3i","version":"1"});
    params["_meta"]["io.modelcontextprotocol/clientCapabilities"] = json!({});
    server
        .request(Method::POST, "/mcp")
        .bearer_auth(bearer)
        .header("Mcp-Protocol-Version", PROTOCOL)
        .header("Mcp-Method", method)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::ACCEPT, "application/json, text/event-stream")
        .body(rpc(1, method, params).to_string())
}

pub(super) fn list_params(cursor: &Value) -> Value {
    if cursor.is_null() {
        json!({})
    } else {
        json!({"cursor":cursor})
    }
}

pub(super) fn metadata_tool(
    server: &Assembly,
    access: &str,
    tool: &str,
    id: uuid::Uuid,
    proof: Option<&str>,
    arguments: Value,
) -> RequestBuilder {
    let mut metadata = json!({"checklist/command-id":id});
    if let Some(proof) = proof {
        metadata["checklist/command-admission"] = json!(proof);
    }
    modern(
        server,
        access,
        "tools/call",
        json!({"name":tool,"arguments":arguments,"_meta":metadata}),
    )
    .header("Mcp-Name", tool)
}

pub(super) async fn direct_catalog(server: &Assembly, bearer: &str) -> BTreeMap<String, Value> {
    let mut items = BTreeMap::new();
    let mut cursor = Value::Null;
    for _ in 0..16 {
        let (_, out) = json_response(
            modern(server, bearer, "tools/list", list_params(&cursor)),
            StatusCode::OK,
        )
        .await;
        let next = append_tools(&mut items, &out);
        if next.is_null() {
            return items;
        }
        assert_ne!(next, cursor, "HTTPS catalog cursor made no progress");
        cursor = next;
    }
    panic!("HTTPS catalog exceeds 16 pages");
}

pub(super) fn append_tools(entries: &mut BTreeMap<String, Value>, reply: &Value) -> Value {
    assert_eq!(reply["jsonrpc"], "2.0");
    assert!(
        reply.get("error").is_none(),
        "catalog returned a protocol error"
    );
    let result = &reply["result"];
    for tool in result["tools"].as_array().expect("catalog tools array") {
        let name = tool["name"].as_str().expect("tool name");
        assert!(
            entries.insert(name.to_owned(), tool.clone()).is_none(),
            "duplicate tool {name}"
        );
    }
    if let Some(cursor) = result["nextCursor"].as_str() {
        assert!(!cursor.is_empty());
    }
    result["nextCursor"].clone()
}

pub(super) async fn assert_assembled_refusal(
    server: &Assembly,
    bearer: &str,
    tool: &str,
    args: Value,
    code: &str,
) {
    let (_, reply) = json_response(
        modern(
            server,
            bearer,
            "tools/call",
            json!({"name":tool,"arguments":args}),
        )
        .header("Mcp-Name", tool),
        StatusCode::OK,
    )
    .await;
    assert_tool_refusal(&reply, tool, code);
}

pub(super) async fn assert_admitted_refusal(
    server: &Assembly,
    caller: &Credentials,
    tool: &str,
    args: Value,
    code: &str,
) {
    let issued = server.mint(caller).await;
    let request = metadata_tool(
        server,
        &caller.access_token,
        tool,
        issued.id,
        Some(&issued.proof),
        args,
    );
    let (_, reply) = json_response(request, StatusCode::OK).await;
    assert_tool_refusal(&reply, tool, code);
}

fn assert_tool_refusal(reply: &Value, tool: &str, code: &str) {
    assert!(reply.get("error").is_none(), "expected an MCP tool error");
    assert_eq!(reply["result"]["isError"], true, "{tool}: {reply}");
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"], code,
        "{tool}: {reply}"
    );
    assert_eq!(reply["result"]["content"][0]["type"], "text");
}
