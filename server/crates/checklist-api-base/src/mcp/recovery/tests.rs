use super::*;
use serde_json::json;

fn tool_err(data: Value) -> Value {
    json!({
        "isError": true,
        "content": [{"type": "text", "text": data.to_string()}],
        "structuredContent": data,
    })
}

fn tool_ok(data: Value) -> Value {
    json!({
        "isError": false,
        "content": [{"type": "text", "text": data.to_string()}],
        "structuredContent": data,
    })
}

#[test]
fn missing_scope_points_to_project_resolve_without_echoing_invalid_values() {
    let args = json!({"project_id": "bad\nsecret-token", "task_id": "CORE-1"});
    let mut reply =
        tool_err(json!({"error": {"code": "INVALID_INPUT", "details": {"field": "project_id"}}}));
    decorate_tool_reply(
        &mut reply,
        &CallHint {
            tool: "task_get",
            read_only: true,
            args: &args,
        },
        OutcomeSpec {
            code: "INVALID_INPUT".into(),
            write_outcome: json!("rejected_before_execution"),
            retryable: true,
            intent_policy: json!("new_intent_after_change"),
        },
    );
    let body = &reply["structuredContent"];
    assert_eq!(body["write_outcome"], "rejected_before_execution");
    assert_eq!(body["error"]["details"], json!({"field": "project_id"}));
    assert_eq!(
        body["recovery"]["affected"],
        json!({"field": "project_id", "resource": "project"})
    );
    assert_eq!(body["recovery"]["next_action"]["tool"], "project_resolve");
    assert_eq!(body["recovery"]["next_action"]["arguments"], json!({}));
    assert!(
        !reply["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("secret-token")
    );
}

#[test]
fn revision_conflict_exposes_current_revision_and_scoped_read() {
    let args = json!({
        "project_id": "proj-1",
        "task_id": "CORE-9",
        "expected_revision": 2,
        "claim_token": "super-secret-claim-token"
    });
    let mut reply = tool_err(json!({
        "command_id": "11111111-1111-4111-8111-111111111111",
        "command_outcome": "rejected",
        "error": {"code": "REVISION_CONFLICT", "details": {"current_revision": 5}}
    }));
    decorate_tool_reply(
        &mut reply,
        &CallHint {
            tool: "task_edit",
            read_only: false,
            args: &args,
        },
        OutcomeSpec {
            code: "REVISION_CONFLICT".into(),
            write_outcome: json!("stale_inputs"),
            retryable: true,
            intent_policy: json!("new_intent_after_change"),
        },
    );
    let rec = &reply["structuredContent"]["recovery"];
    assert_eq!(reply["structuredContent"]["write_outcome"], "stale_inputs");
    assert_eq!(
        reply["structuredContent"]["error"]["details"],
        json!({"current_revision": 5})
    );
    assert_eq!(rec["current_revision"], 5);
    assert_eq!(
        rec["affected"],
        json!({"field": "expected_revision", "resource": "task"})
    );
    assert_eq!(rec["next_action"]["tool"], "task_context");
    assert_eq!(
        rec["next_action"]["arguments"],
        json!({"project_id": "proj-1", "task_id": "CORE-9", "detail_level": "full"})
    );
    assert!(!rec.to_string().contains("super-secret-claim-token"));
}

#[test]
fn auth_denials_and_not_found_omit_inaccessible_identifiers() {
    let args = json!({"project_id": "foreign-proj", "task_id": "FOREIGN-1"});
    let mut forbidden = tool_err(json!({"error": {"code": "FORBIDDEN", "details": {}}}));
    decorate_tool_reply(
        &mut forbidden,
        &CallHint {
            tool: "task_get",
            read_only: true,
            args: &args,
        },
        OutcomeSpec {
            code: "FORBIDDEN".into(),
            write_outcome: json!("rejected_before_execution"),
            retryable: false,
            intent_policy: json!("do_not_retry"),
        },
    );
    let rec = &forbidden["structuredContent"]["recovery"];
    assert_eq!(rec["next_action"]["tool"], "project_list");
    assert_eq!(rec["next_action"]["arguments"], json!({}));
    assert!(!rec.to_string().contains("foreign-proj"));
    assert!(!rec.to_string().contains("FOREIGN-1"));

    let scoped = json!({"project_id": "allowed-proj", "task_id": "FOREIGN-99"});
    let mut missing =
        tool_err(json!({"error": {"code": "NOT_FOUND", "details": {"field": "task_id"}}}));
    decorate_tool_reply(
        &mut missing,
        &CallHint {
            tool: "task_get",
            read_only: true,
            args: &scoped,
        },
        OutcomeSpec {
            code: "NOT_FOUND".into(),
            write_outcome: json!("rejected_before_execution"),
            retryable: true,
            intent_policy: json!("new_intent_after_change"),
        },
    );
    let mrec = &missing["structuredContent"]["recovery"];
    assert_eq!(mrec["next_action"]["tool"], "task_list");
    assert_eq!(
        mrec["next_action"]["arguments"],
        json!({"project_id": "allowed-proj"})
    );
    assert!(!mrec.to_string().contains("FOREIGN-99"));
}

#[test]
fn cursor_reset_strips_stale_cursor_and_keeps_safe_filters() {
    let expected = json!({
        "project_id": "proj-1",
        "epic_id": "CL-E1",
        "triage_id": "CL-T1",
        "text": "Pim\u{2019}s 568 \u{00d7} 320",
        "keys": ["CL-1", "CL-2"],
        "status_ids": ["status-queued"],
        "fields": ["key", "title"],
        "archived": false,
        "limit": 25,
        "detail_level": "full"
    });
    let mut args = expected.clone();
    args["cursor"] = json!("stale-opaque-cursor-secret");
    let mut reply = tool_err(json!({"error": {"code": "CURSOR_RESET", "details": {}}}));
    decorate_tool_reply(
        &mut reply,
        &CallHint {
            tool: "task_list",
            read_only: true,
            args: &args,
        },
        OutcomeSpec {
            code: "CURSOR_RESET".into(),
            write_outcome: json!("stale_inputs"),
            retryable: true,
            intent_policy: json!("new_intent_after_change"),
        },
    );
    let rec = &reply["structuredContent"]["recovery"];
    assert_eq!(
        rec["affected"],
        json!({"field": "cursor", "resource": "cursor"})
    );
    assert_eq!(rec["next_action"]["tool"], "task_list");
    assert_eq!(rec["next_action"]["arguments"], expected);
    assert!(!rec.to_string().contains("stale-opaque-cursor-secret"));
}

#[test]
fn cursor_reset_drops_invalid_and_oversized_filters() {
    let bad = json!({
        "project_id": "proj-1",
        "text": "x".repeat(4001),
        "keys": ["ok", ""],
        "status_ids": ["bad\nval"],
        "fields": ["ok"],
        "cursor": "stale"
    });
    let next = next_action_for("task_list", true, bad, "CURSOR_RESET", json!({}));
    assert_eq!(
        next["arguments"],
        json!({"project_id": "proj-1", "fields": ["ok"]})
    );
}

#[test]
fn accepted_and_applied_writes_get_distinct_write_outcomes() {
    let op = "22222222-2222-4222-8222-222222222222";
    let args = json!({"project_id": "proj-1"});
    let mut accepted = tool_ok(json!({
        "command_id": "11111111-1111-4111-8111-111111111111",
        "operation_id": op,
        "command_outcome": "accepted",
        "data": {"id": op, "state": "queued", "revision": 1}
    }));
    decorate_tool_reply(
        &mut accepted,
        &CallHint {
            tool: "task_bulk_edit",
            read_only: false,
            args: &args,
        },
        OutcomeSpec {
            code: "OPERATION_ACCEPTED".into(),
            write_outcome: json!("accepted"),
            retryable: true,
            intent_policy: json!("wait_for_operation"),
        },
    );
    assert_eq!(accepted["structuredContent"]["write_outcome"], "accepted");
    assert_eq!(
        accepted["structuredContent"]["recovery"]["next_action"]["tool"],
        "operation_wait"
    );
    assert_eq!(
        accepted["structuredContent"]["recovery"]["next_action"]["arguments"],
        json!({"operation_id": op, "project_id": "proj-1"})
    );

    assert_eq!(
        apply_applied_raw(r#"{"command_id":"c","data":{"n":1.2300e+03}}"#.into()),
        r#"{"write_outcome":"applied","command_id":"c","data":{"n":1.2300e+03}}"#
    );
}

fn next_action_for(tool: &str, read_only: bool, args: Value, code: &str, details: Value) -> Value {
    let mut reply = tool_err(json!({"error": {"code": code, "details": details}}));
    decorate_tool_reply(
        &mut reply,
        &CallHint {
            tool,
            read_only,
            args: &args,
        },
        OutcomeSpec {
            code: code.into(),
            write_outcome: json!("stale_inputs"),
            retryable: true,
            intent_policy: json!("new_intent_after_change"),
        },
    );
    reply["structuredContent"]["recovery"]["next_action"].clone()
}

#[test]
fn review_read_emits_review_context_only_with_all_five_required_fields() {
    let full = json!({
        "project_id": "proj-1",
        "review_request_id": "req-1",
        "task_id": "CORE-1",
        "target_manifest_id": "man-1",
        "gate": "review"
    });
    let complete = next_action_for(
        "review_context",
        true,
        full.clone(),
        "EVIDENCE_STALE",
        json!({}),
    );
    assert_eq!(complete["tool"], "review_context");
    assert_eq!(complete["arguments"], full);

    let bad_gate = next_action_for(
        "review_context",
        true,
        full.clone(),
        "INVALID_INPUT",
        json!({"field": "gate"}),
    );
    assert_eq!(bad_gate["tool"], "task_context");
    assert_eq!(
        bad_gate["arguments"],
        json!({"project_id": "proj-1", "task_id": "CORE-1", "detail_level": "full"})
    );

    let bad_task = next_action_for(
        "review_context",
        true,
        full,
        "INVALID_INPUT",
        json!({"field": "task_id"}),
    );
    assert_eq!(bad_task["tool"], "task_list");
    assert_eq!(
        bad_task["arguments"],
        json!({"project_id": "proj-1", "fields": ["title", "status_name", "active_attempt_id", "current_manifest_id", "active_verification_request_id"]})
    );
}

#[test]
fn review_read_falls_back_for_partial_review_mutations_and_fills_task_from_details() {
    let record_no_task = next_action_for(
        "review_record",
        false,
        json!({"project_id": "proj-1", "review_request_id": "req-1", "manifest_id": "man-1", "gate": "review"}),
        "REVISION_CONFLICT",
        json!({}),
    );
    assert_eq!(record_no_task["tool"], "task_list");
    assert_eq!(
        record_no_task["arguments"],
        json!({"project_id": "proj-1", "fields": ["title", "status_name", "active_attempt_id", "current_manifest_id", "active_verification_request_id"]})
    );

    let request_partial = next_action_for(
        "review_request",
        false,
        json!({"project_id": "proj-1", "task_id": "CORE-1", "manifest_id": "man-1", "gate": "review"}),
        "REVISION_CONFLICT",
        json!({}),
    );
    assert_eq!(request_partial["tool"], "task_context");
    assert_eq!(
        request_partial["arguments"],
        json!({"project_id": "proj-1", "task_id": "CORE-1", "detail_level": "full"})
    );

    let draft_with_task = next_action_for(
        "review_draft_save",
        false,
        json!({"project_id": "proj-1", "review_request_id": "req-1", "target_manifest_id": "man-1", "gate": "review"}),
        "EVIDENCE_STALE",
        json!({"task_id": "CORE-1"}),
    );
    assert_eq!(draft_with_task["tool"], "review_context");
    assert_eq!(
        draft_with_task["arguments"],
        json!({
            "project_id": "proj-1",
            "review_request_id": "req-1",
            "task_id": "CORE-1",
            "target_manifest_id": "man-1",
            "gate": "review"
        })
    );
}

#[test]
fn group_membership_routes_epic_kind_to_epic_list_and_triage_to_triage_list() {
    let epic = next_action_for(
        "group_membership",
        false,
        json!({"project_id": "proj-1", "kind": "epic", "group_id": "epic-2", "task_id": "CORE-1"}),
        "REVISION_CONFLICT",
        json!({}),
    );
    assert_eq!(epic["tool"], "epic_list");
    assert_eq!(
        epic["arguments"],
        json!({"project_id": "proj-1", "epic_id": "epic-2"})
    );

    let epic_missing = next_action_for(
        "group_membership",
        false,
        json!({"project_id": "proj-1", "kind": "epic", "group_id": "missing-epic"}),
        "NOT_FOUND",
        json!({"field": "group_id"}),
    );
    assert_eq!(epic_missing["tool"], "epic_list");
    assert_eq!(epic_missing["arguments"], json!({"project_id": "proj-1"}));

    let triage = next_action_for(
        "group_membership",
        false,
        json!({"project_id": "proj-1", "group_id": "tri-1", "task_id": "CORE-1"}),
        "REVISION_CONFLICT",
        json!({}),
    );
    assert_eq!(triage["tool"], "triage_list");
    assert_eq!(
        triage["arguments"],
        json!({"project_id": "proj-1", "triage_id": "tri-1",
            "fields": ["name", "status_name", "plan", "orchestrator", "task_ids"]})
    );
}
