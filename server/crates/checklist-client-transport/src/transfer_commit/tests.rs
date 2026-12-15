use super::*;

fn refusal(structured: Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 7,
        "result": {"isError": true, "structuredContent": structured}
    })
}

fn outcome(reply: &Value) -> &Value {
    &reply["result"]["structuredContent"]["command_outcome"]
}

#[test]
fn an_explicit_rejection_survives_an_unavailable_store() {
    let command = Uuid::new_v4();
    let rejected = json!({
        "command_id": command,
        "command_outcome": "rejected",
        "error": {"code": "STORE_UNAVAILABLE", "http_status": 503, "details": {}}
    });
    let write = finalize_write_reply(Ok(refusal(rejected.clone())), command, false);
    assert_eq!(outcome(&write.unwrap()), "rejected");
    let replay = finalize_replay_reply(Ok(refusal(rejected)), command);
    assert_eq!(outcome(&replay.unwrap()), "rejected");

    let not_committed = json!({
        "command_outcome": "not_committed",
        "error": {"code": "OBJECT_WORK_BUSY", "http_status": 503, "details": {}}
    });
    let write = finalize_write_reply(Ok(refusal(not_committed.clone())), command, false);
    assert_eq!(outcome(&write.unwrap()), "not_committed");
    // A replay still needs its own command ID to prove the stated outcome.
    let replay = finalize_replay_reply(Ok(refusal(not_committed)), command);
    assert_eq!(replay, Err(Error::Unknown(command)));
}

#[test]
fn an_unavailable_store_without_an_outcome_stays_unknown() {
    let command = Uuid::new_v4();
    let structured = json!({
        "error": {"code": "STORE_UNAVAILABLE", "http_status": 503, "details": {}},
        "write_outcome": "rejected_before_execution"
    });
    let reply = finalize_write_reply(Ok(refusal(structured)), command, false).unwrap();
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["command_outcome"], "unknown");
    assert_eq!(data["command_id"], json!(command.to_string()));
}
