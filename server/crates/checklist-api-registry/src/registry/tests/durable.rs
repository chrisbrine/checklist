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
    let args = json!({"project_id":PROJECT,
            "recipient":{"kind":"session","session_id":REVIEWER},"body":"One committed message"});
    let (receipt, command) = fixture
        .admitted_call(token, "message_send", args, (transport, refusal))
        .await;
    assert_eq!(receipt["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(receipt["command_id"], json!(command));
    let args = json!({"project_id":PROJECT,"command_id":command});
    let refused_lookup = fixture
        .call(token, "command_status", args.clone(), transport, refusal)
        .await;
    assert_eq!(refused_lookup["error"]["code"], "RECEIPT_UNAVAILABLE");
    assert_eq!(refused_lookup["command_id"], json!(command));
    let recovered = fixture.call(token, "command_status", args, JSON, "").await;
    assert_eq!(recovered["command_id"], json!(command));
    assert_eq!(recovered["command_outcome"], "succeeded");
    check_expired(fixture, token, transport, refusal, &command).await;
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
