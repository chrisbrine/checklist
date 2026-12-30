use super::*;

// Each row is an independent role fixture. Receipt reads share project_list;
// service diagnostics require no enrolled capability.
const READ_CAPS: &[&str] = &[
    "message_send",
    "project_list",
    "history_list",
    "message_delivery_list",
    "work_health_get",
];

async fn reviewer_fixture(label: &str) -> (Assembly, Credentials, Value) {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(READ_CAPS).await;
    let reviewer = server
        .enroll(&machine, &key, &binding("reviewer", label, READ_CAPS))
        .await;
    let task = catalog_ticket(&server, label).await;
    (server, reviewer, task)
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: scoped activity reads"
)]
async fn reviewer_activity_reads_keep_project_and_subject_scope() {
    let (server, reviewer, task) = reviewer_fixture("reviewer-activity").await;
    let sent = server
        .owner_command(
            "message_send",
            Some(PROJECT),
            &json!({"task_id":task,"body":"Synthetic reviewer delivery"}),
        )
        .await;
    let (_, sent) = assembly::response_json(sent, StatusCode::OK).await;
    for (tool, mut args) in [
        ("history_list", json!({"project_id":PROJECT,"task_id":task})),
        (
            "work_health_get",
            json!({"project_id":PROJECT,"task_id":task}),
        ),
        (
            "message_delivery_list",
            json!({"project_id":PROJECT,"message_id":sent["data"]["id"],"task_id":task}),
        ),
    ] {
        let reply = catalog_tool(&server, &reviewer, tool, args.clone()).await;
        assert_eq!(reply["result"]["isError"], false, "{tool}: {reply}");
        args["project_id"] = json!(OTHER_PROJECT);
        assert_assembled_refusal(&server, &reviewer.access_token, tool, args, "FORBIDDEN").await;
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and assembled HTTPS"
)]
async fn reviewer_rich_message_immediate_and_replay_keep_number_tokens() {
    let (server, reviewer, task) = reviewer_fixture("reviewer-rich").await;
    for token in [
        "18446744073709551616",
        "-9223372036854775809",
        "0.12345678901234567890123456789012345678",
    ] {
        let issued = server.mint(&reviewer).await;
        let wire = rich_message_wire(&issued, &task, token);
        assert_rich_message_twice(&server, &reviewer, &wire, token).await;
        let receipt = send(
            modern(
                &server,
                &reviewer.access_token,
                "tools/call",
                json!({"name":"command_status","arguments":{"command_id":issued.id}}),
            )
            .header("Mcp-Name", "command_status"),
        )
        .await;
        let body = receipt.text().await.unwrap();
        assert!(body.contains(&format!("\"y\":{token}")), "{body}");
    }
}

fn rich_message_wire(issued: &assembly::Admission, task: &Value, token: &str) -> String {
    let body = format!("Frame count: {token}");
    let params = json!({"name":"message_send","arguments":{
        "command_id":issued.id,"project_id":PROJECT,"task_id":task,"body":body,
        "content":{"schema_version":1,"blocks":[{"block_id":"frame-count","type":"chart",
            "fallback":body,"chart_kind":"line","x_label":"Frame","y_label":"Count",
            "series":[{"label":"Measured","points":[{"x":1,"y":"$TOKEN"}]}]}]}},
        "_meta":{"checklist/command-id":issued.id,"checklist/command-admission":issued.proof,
            "io.modelcontextprotocol/protocolVersion":PROTOCOL,
            "io.modelcontextprotocol/clientInfo":{"name":"checklist-3i","version":"1"},
            "io.modelcontextprotocol/clientCapabilities":{}}});
    rpc(1, "tools/call", params)
        .to_string()
        .replace("\"$TOKEN\"", token)
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and assembled HTTPS"
)]
async fn disabled_assistant_send_keeps_worker_scope_and_creates_no_message() {
    let server = Assembly::start().await;
    let (key, machine) = server.machine(&["full"]).await;
    let spec = binding("worker", "disabled-assistant", &["full"]);
    let worker = server.enroll(&machine, &key, &spec).await;
    let catalog = direct_catalog(&server, &worker.access_token).await;
    assert!(!catalog.contains_key("agent_message_send") && !catalog.contains_key("agent_resolve"));
    let sql = "SELECT count(*) FROM checklist.messages";
    let before: i64 = sqlx::query_scalar(sql)
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    let body = json!({"recipient_target":"synthetic-unavailable","body":"Synthetic"});
    let (tool, code) = ("agent_message_send", "TOOL_UNAVAILABLE");
    let token = &worker.access_token;
    for project in [PROJECT, OTHER_PROJECT] {
        let mut args = body.clone();
        args["project_id"] = json!(project);
        support::assert_admitted_refusal(&server, &worker, tool, args.clone(), code).await;
        assert_assembled_refusal(&server, token, tool, args, code).await;
    }
    let issued = server.mint(&worker).await;
    let req = server.command(tool, Some(PROJECT), &body, &worker, &issued);
    assert_eq!(send(req).await.status(), StatusCode::NOT_FOUND);
    let after: i64 = sqlx::query_scalar(sql)
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
    assert_eq!(before, after);
}

async fn assert_rich_message_twice(
    server: &Assembly,
    reviewer: &Credentials,
    wire: &str,
    token: &str,
) {
    for _ in 0..2 {
        let reply = send(
            modern(server, &reviewer.access_token, "tools/call", json!({}))
                .header("Mcp-Name", "message_send")
                .body(wire.to_owned()),
        )
        .await;
        assert_eq!(reply.status(), StatusCode::OK);
        let body = reply.text().await.unwrap();
        assert!(body.contains(&format!("\"y\":{token}")), "{body}");
        assert!(!body.contains("\"isError\":true"), "{body}");
    }
}
