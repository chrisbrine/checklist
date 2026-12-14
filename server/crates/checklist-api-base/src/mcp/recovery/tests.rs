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
    let args = json!({
        "project_id": "proj-1",
        "epic_id": "epic-1",
        "limit": 25,
        "cursor": "stale-opaque-cursor-secret"
    });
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
    assert_eq!(
        rec["next_action"]["arguments"],
        json!({"project_id": "proj-1", "epic_id": "epic-1", "limit": 25})
    );
    assert!(!rec.to_string().contains("stale-opaque-cursor-secret"));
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
