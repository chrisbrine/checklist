use super::*;
use checklist_client_transport::transfer_commit::{proven_reply, write_reply};

mod scoped_batch;
mod stale_keepalive;
pub(super) mod upload_retry;

#[test]
fn transfer_in_flight_keeps_the_code_and_command_outcome_on_replay() {
    let command = Uuid::from_u128(42);
    let refusal = tool_error(
        json!(1),
        "OBJECT_TRANSFER_IN_FLIGHT",
        "The object transfer is still active.",
        Some(command),
    );
    for replay in [false, true] {
        assert_eq!(
            write_reply(Ok(refusal.clone()), command, replay),
            Ok(refusal.clone())
        );
        assert_eq!(
            write_reply(Ok(refusal.clone()), Uuid::from_u128(43), replay),
            Err(Error::Unknown(Uuid::from_u128(43)))
        );
    }
}

#[test]
fn local_asset_replay_keeps_the_command_id_when_access_is_lost() {
    let command = Uuid::from_u128(42);
    let reply = tool_error(json!(1), "FILE_ACCESS_REQUIRED", "asset unavailable", None);
    assert_eq!(
        asset_replay_reply(reply.clone(), Some(command)),
        unknown_outcome(json!(1), command)
    );
    assert_eq!(asset_replay_reply(reply.clone(), None), reply);
}

#[test]
fn attachment_metadata_bypasses_broker_command_admission() {
    for (name, args, read) in [
        ("attachment_read", json!({"attachment_id":"a"}), true),
        (
            "attachment_read",
            json!({"representation":"metadata"}),
            true,
        ),
        (
            "attachment_read",
            json!({"representation":"original"}),
            false,
        ),
        (
            "attachment_read",
            json!({"representation":"preview"}),
            false,
        ),
        ("attachment_read", json!({"representation":null}), false),
        ("attachment_read_release", json!({}), false),
    ] {
        assert_eq!(
            attachment_metadata_call(&json!({"name":name,"arguments":args})),
            read,
            "{name}: {args}"
        );
    }
}

#[test]
fn recovery_without_admission_names_the_code_and_the_new_command_route() {
    let command = Uuid::from_u128(7);
    let refusal = tool_error(
        json!(3),
        "COMMAND_ADMISSION_REQUIRED",
        "no admission",
        Some(command),
    );
    let reply = proven_reply(Ok(refusal), command, true).expect("tool result");
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], "COMMAND_ADMISSION_REQUIRED");
    assert_eq!(data["command_outcome"], "unknown");
    assert_eq!(data["command_id"], json!(command));
    assert!(
        data["error"]["message"]
            .as_str()
            .unwrap()
            .ends_with("For a new command, omit command_id.")
    );
    let admitted = tool_error(
        json!(3),
        "COMMAND_ADMISSION_REQUIRED",
        "stale",
        Some(command),
    );
    assert_eq!(
        proven_reply(Ok(admitted), command, false),
        Err(Error::Unknown(command))
    );
    let other = tool_error(json!(3), "CHECKLIST_UNAVAILABLE", "down", None);
    assert_eq!(
        proven_reply(Ok(other), command, true),
        Err(Error::Unknown(command))
    );
}

#[test]
fn client_unknown_outcome_exposes_reconcile_recovery_contract() {
    let command = Uuid::from_u128(99);
    let reply = unknown_outcome(json!(1), command);
    let data = &reply["result"]["structuredContent"];
    assert_eq!(reply["result"]["isError"], true);
    assert_eq!(
        json!([
            &data["error"]["code"],
            &data["command_outcome"],
            &data["write_outcome"],
            &data["recovery"]["retry"]["intent_policy"],
            &data["recovery"]["next_action"]["tool"],
            &data["recovery"]["next_action"]["arguments"],
        ]),
        json!([
            "COMMAND_OUTCOME_UNKNOWN",
            "unknown",
            "unknown",
            "reconcile_original_intent",
            "command_status",
            {"command_id": command},
        ])
    );
}

fn seed_pending(mcp: &mut Mcp, command: Uuid, name: &str) {
    let admission: Admission = serde_json::from_value(json!({
        "command_id": command,
        "command_admission": upload_retry::PROOF
    }))
    .unwrap();
    mcp.pending.insert(
        command,
        Pending {
            name: name.into(),
            id_in_arguments: true,
            intent: intent_digest(name, &serde_json::Map::new()).unwrap(),
            admission,
            file_scope_proof: None,
        },
    );
}

async fn run_finish_write_case(name: &str, command: Uuid, structured: Value) -> (Value, bool) {
    let body = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "result": {"isError": true, "structuredContent": structured}
    });
    let (session, _requests) = upload_retry::fake_server(vec![("200 OK", body)]).await;
    let mut mcp = Mcp::new(session);
    seed_pending(&mut mcp, command, name);
    let mut verify = async |_| Ok(None);
    let mut binding = channel::LiveBinding::new(None, &mut verify);
    let params = json!({
        "name": name,
        "arguments": {"command_id": command},
        "_meta": {COMMAND_ADMISSION: upload_retry::PROOF}
    });
    let reply = mcp
        .finish_write(&json!(1), &params, command, (None, false), &mut binding)
        .await
        .unwrap();
    (reply, mcp.pending.contains_key(&command))
}

async fn run_ambiguous_finish_case(expected_code: &str, mut structured: Value) {
    let command = Uuid::new_v4();
    if structured.get("command_outcome").is_some() {
        structured["command_id"] = json!(command);
    }
    let (reply, still_pending) = run_finish_write_case("attachment_add", command, structured).await;
    assert!(
        still_pending,
        "{expected_code} must not evict pending command_id"
    );
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["error"]["code"], expected_code);
    assert_eq!(data["command_id"], json!(command));
    assert_eq!(data["command_outcome"], "unknown");
    assert_eq!(data["write_outcome"], "unknown");
    assert_eq!(
        data["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );
    assert_eq!(data["recovery"]["next_action"]["tool"], "command_status");
    assert_eq!(
        data["recovery"]["next_action"]["arguments"]["command_id"],
        json!(command)
    );
    let text: Value =
        serde_json::from_str(reply["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(&text, data);
}

#[tokio::test]
async fn finish_write_preserves_pending_command_on_ambiguous_store_unavailable_and_503() {
    let cases = [
        (
            "STORE_UNAVAILABLE",
            json!({
                "error": {"code": "STORE_UNAVAILABLE", "http_status": 503, "details": {}},
                "write_outcome": "rejected_before_execution",
                "recovery": {"write_outcome": "rejected_before_execution"}
            }),
        ),
        (
            "STORE_UNAVAILABLE",
            json!({
                "command_outcome": "unknown",
                "error": {"code": "STORE_UNAVAILABLE", "http_status": 503, "details": {}}
            }),
        ),
        (
            "OBJECT_WORK_BUSY",
            json!({"error": {"code": "OBJECT_WORK_BUSY", "http_status": 503, "details": {}}}),
        ),
        (
            "OPERATION_INTERRUPTED",
            json!({"error": {"code": "OPERATION_INTERRUPTED", "details": {"recoverable": false}}}),
        ),
    ];
    for (expected_code, structured) in cases {
        run_ambiguous_finish_case(expected_code, structured).await;
    }
}

#[tokio::test]
async fn finish_write_evicts_pending_command_on_definite_rejection() {
    let command = Uuid::new_v4();
    let structured = json!({
        "command_id": command,
        "command_outcome": "rejected",
        "error": {"code": "REVISION_CONFLICT", "http_status": 412, "details": {}}
    });
    let (reply, still_pending) = run_finish_write_case("task_edit", command, structured).await;
    assert!(!still_pending);
    assert_eq!(
        reply["result"]["structuredContent"]["command_outcome"],
        "rejected"
    );
}
