use super::*;

#[test]
fn setup_tool_errors_carry_write_outcome_and_recovery() {
    let cmd = Uuid::new_v4();
    let cases = [
        (
            setup_response(
                Some("tools/call"),
                &json!({"name": "task_list", "arguments": {}}),
                json!(1),
            ),
            "PROJECT_SETUP_REQUIRED",
            "rejected_before_execution",
            "new_intent_after_change",
            "service_info",
        ),
        (
            project_reply(json!(2), cmd, Ok(Err(Error::Invalid("bad")))).0,
            "INVALID_INPUT",
            "rejected_before_execution",
            "new_intent_after_change",
            "service_info",
        ),
        (
            project_reply(json!(3), cmd, Ok(Err(Error::Http(StatusCode::FORBIDDEN)))).0,
            "PROJECT_SETUP_REFUSED",
            "rejected_before_execution",
            "do_not_retry",
            "service_info",
        ),
        (
            project_reply(json!(4), cmd, Ok(Err(Error::Network))).0,
            "COMMAND_OUTCOME_UNKNOWN",
            "unknown",
            "reconcile_original_intent",
            "command_status",
        ),
        (
            tool_error(json!(5), "WORKSPACE_MISMATCH", "wrong workspace", None),
            "WORKSPACE_MISMATCH",
            "rejected_before_execution",
            "new_intent_after_change",
            "service_info",
        ),
    ];
    for (reply, code, outcome, policy, tool) in cases {
        let sc = &reply["result"]["structuredContent"];
        assert_eq!(sc["error"]["code"], code);
        assert_eq!(sc["write_outcome"], outcome);
        assert_eq!(sc["recovery"]["code"], code);
        assert_eq!(sc["recovery"]["retry"]["intent_policy"], policy);
        assert_eq!(sc["recovery"]["next_action"]["tool"], tool);
    }
}

#[test]
fn setup_service_info_exposes_server_contract_and_skill_check() {
    let info = setup_response(
        Some("tools/call"),
        &json!({"name": "service_info"}),
        json!(6),
    );
    let sc = &info["result"]["structuredContent"];
    assert_eq!(
        sc["server_contract"]["server_version"],
        env!("CARGO_PKG_VERSION")
    );
    assert_eq!(
        sc["server_contract"]["mcp_protocol"],
        crate::commands::mcp::PROTOCOL
    );
    assert!(
        sc["worker_skill_check"]
            .as_str()
            .unwrap()
            .contains("`python3 /workspaces/checklist/script/install_skill.py --status`")
    );
}
