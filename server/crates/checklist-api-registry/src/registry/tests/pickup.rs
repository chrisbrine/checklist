use super::*;

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let sender = fixture
        .agent("core-a-sender", "worker", &["message_send"])
        .await;
    for (session, role) in [
        (WORKER, "worker"),
        (REVIEWER, "reviewer"),
        (ORCHESTRATOR, "orchestrator"),
    ] {
        check_role(&fixture, &sender, session, role).await;
    }
}

async fn check_role(fixture: &Fixture, sender: &str, session: &str, role: &str) {
    let token = fixture
        .agent(session, role, &["session_inbox", "message_ack"])
        .await;
    let sent = send_note(fixture, sender, session, "One scoped note").await;
    let list = fixture
        .rpc(&token, "tools/list", None, Value::Null, (JSON, ""))
        .await;
    for name in ["session_inbox", "message_ack"] {
        assert!(
            list["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| tool["name"] == name),
            "{role} {name}"
        );
    }
    let pickup = check_raw_pickup(fixture, &token).await;
    let delivery = &pickup["deliveries"][0];
    assert_eq!(delivery["recipient_session_id"], session);
    assert_eq!(delivery["message_id"], sent["data"]["id"]);
    let admission = fixture.service.mint(&token, Audience::Agent).await.unwrap();
    let (status, wire) = fixture.request(&format!(
            "POST /v1/commands/message_ack HTTP/1.1\r\nAuthorization: Bearer {token}\r\n\
             Content-Type: application/json\r\nChecklist-Command-Admission: {}", admission.proof()
        ), &json!({"project_id":PROJECT,"command_id":admission.command_id.to_string(),"delivery_id":delivery["id"]}).to_string()).await;
    assert_eq!(status, 200, "{wire}");
    let result: Value = serde_json::from_str(&wire).unwrap();
    assert_eq!(result["data"]["state"], "acknowledged");

    check_revocation(fixture, &token, session).await;
}

async fn check_raw_pickup(fixture: &Fixture, token: &str) -> Value {
    let structured = fixture
        .call(token, "service_info", json!({}), JSON, "")
        .await;
    assert_eq!(
        structured["_checklist"]["pending_notes"]["status"],
        "pending_pickup"
    );
    let raw = fixture
        .rpc(
            token,
            "tools/call",
            Some("session_inbox"),
            json!({"project_id":PROJECT}),
            (JSON, ""),
        )
        .await;
    let result = &raw["result"];
    assert_eq!(result["isError"], false);
    assert_eq!(result["content"].as_array().unwrap().len(), 1);
    assert!(result["structuredContent"].get("_checklist").is_none());
    result["structuredContent"].clone()
}

async fn check_revocation(fixture: &Fixture, token: &str, session: &str) {
    sqlx::query("UPDATE checklist.project_grants SET capabilities='[]' WHERE project_id=$1 AND issuer_id=$2")
            .bind(PROJECT).bind(session).execute(&fixture.pool).await.unwrap();
    let denied = fixture
        .call(
            token,
            "session_inbox",
            json!({"project_id":PROJECT}),
            JSON,
            "",
        )
        .await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN");
    let status: (i64, i64) = sqlx::query_as(
        "SELECT count(*),count(*) FILTER(WHERE state='acknowledged') FROM checklist.deliveries
             WHERE project_id=$1 AND recipient_session_id=$2",
    )
    .bind(PROJECT)
    .bind(session)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(status, (1, 1));
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1,
                 capabilities='[\"session_inbox\",\"message_ack\"]'
             WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(session)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let pickup = fixture
        .call(
            token,
            "session_inbox",
            json!({"project_id":PROJECT}),
            JSON,
            "",
        )
        .await;
    assert_eq!(pickup["deliveries"], json!([]));
}
