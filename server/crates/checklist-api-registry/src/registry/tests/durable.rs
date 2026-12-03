use super::*;

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let token = fixture
        .agent(WORKER, "worker", &["message_send", "project_list"])
        .await;
    fixture
        .agent(REVIEWER, "reviewer", &["session_inbox"])
        .await;
    for (transport, refusal) in [(JSON, "small"), (SSE, "full")] {
        check_projection(&fixture, &token, transport, refusal).await;
    }
}

async fn check_projection(fixture: &Fixture, token: &str, transport: &str, refusal: &str) {
    let admission = fixture.service.mint(token, Audience::Agent).await.unwrap();
    let mut params = json!({"_meta":{
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "checklist/command-admission":admission.proof()
    }});
    params["name"] = json!("message_send");
    params["arguments"] = json!({"project_id":PROJECT,"command_id":admission.command_id.to_string(),
            "recipient":{"kind":"session","session_id":REVIEWER},"body":"One committed message"});
    let body = json!({"jsonrpc":"2.0","id":41,"method":"tools/call","params":params}).to_string();
    let request = format!(
        "POST /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
             Accept: {transport}\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\n\
             Mcp-Name: message_send\r\nX-Core-Test-Budget: {refusal}"
    );
    let (status, wire) = fixture.request(&request, &body).await;
    assert_eq!(status, 200);
    let wire = wire.strip_prefix("event: message\ndata: ").unwrap_or(&wire);
    let result: Value = serde_json::from_str(wire.trim_end()).unwrap();
    assert_eq!(result["id"], 41);
    let receipt = &result["result"]["structuredContent"];
    assert_eq!(receipt["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(
        receipt["command_id"],
        json!(admission.command_id.to_string())
    );
    let args = json!({"project_id":PROJECT,"command_id":admission.command_id.to_string()});
    let refused_lookup = fixture
        .call(token, "command_status", args.clone(), transport, refusal)
        .await;
    assert_eq!(refused_lookup["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(
        refused_lookup["command_id"],
        json!(admission.command_id.to_string())
    );
    let recovered = fixture.call(token, "command_status", args, JSON, "").await;
    assert_eq!(
        recovered["command_id"],
        json!(admission.command_id.to_string())
    );
    assert_eq!(recovered["command_outcome"], "succeeded");
    check_expired(
        fixture,
        token,
        transport,
        refusal,
        &admission.command_id.to_string(),
    )
    .await;
}

async fn check_expired(
    fixture: &Fixture,
    token: &str,
    transport: &str,
    refusal: &str,
    command_id: &str,
) {
    sqlx::query("UPDATE checklist.commands SET state='expired',result=NULL,payload_id=NULL WHERE command_id=$1")
            .bind(command_id).execute(&fixture.pool).await.unwrap();
    let expired = fixture
        .call(
            token,
            "command_status",
            json!({"project_id":PROJECT,"command_id":command_id}),
            transport,
            refusal,
        )
        .await;
    assert_eq!(expired["error"]["code"], "COMMAND_RESULT_EXPIRED");
}
