use super::*;

mod scoped_batch;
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
