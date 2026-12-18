use super::*;

fn fixture() -> Value {
    json!({
        "review_request": {"id": "req", "project_id": "p", "task_id": "t", "manifest_id": "m", "gate": "review", "state": "queued", "revision": 1},
        "task": {"active_attempt_id": null, "active_verification_request_id": null},
        "review_contract": {"review_policy": {"allowed_providers": ["codex"], "roles": {"reviewer": {"providers": ["codex"]}}}}
    })
}

#[test]
fn missing_or_empty_provider_returns_field_detail() {
    for args in [
        json!({}),
        json!({"provider": ""}),
        json!({"provider": "   "}),
    ] {
        let err = prepare_review_reply(fixture(), &args).unwrap_err();
        assert!(
            matches!(err, ReadError::Rule("INVALID_INPUT", ref details)
                if details["field"] == "provider" && details["expected"].is_string()),
            "{args}: {err:?}"
        );
    }
}

#[test]
fn revision_conflict_names_review_request_target_and_current_revision() {
    let err = prepare_review_reply(
        fixture(),
        &json!({"provider": "codex", "expected_revision": 4}),
    )
    .unwrap_err();
    assert!(
        matches!(err, ReadError::Rule("REVISION_CONFLICT", ref details)
            if details["field"] == "expected_revision"
                && details["target"] == "review_request"
                && details["current_revision"] == 1),
        "{err:?}"
    );
}

#[test]
fn prepared_review_instruction_omits_command_id_and_separates_copy_from_running_claim() {
    let reply = prepare_review_reply(
        fixture(),
        &json!({"provider": "codex", "expected_revision": 1}),
    )
    .unwrap();
    let instruction = reply["instruction"].as_str().unwrap();
    assert!(
        instruction.contains("omit command_id on a fresh MCP write"),
        "{instruction}"
    );
    assert!(instruction.contains("command_status"), "{instruction}");
    assert!(instruction.contains("identical arguments"), "{instruction}");
    assert!(
        instruction.contains("starts no session, binds no folder, and acquires no claim"),
        "{instruction}"
    );
    assert!(!instruction.contains("fresh UUID"), "{instruction}");
    assert_eq!(reply["launch_available"], false);
    assert_eq!(reply["session_connected"], false);
    assert_eq!(reply["claim_acquired"], false);
}
