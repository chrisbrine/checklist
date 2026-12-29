use super::*;
use serde_json::json;

#[test]
fn apply_applied_raw_ignores_nested_write_outcome_and_handles_empty_object() {
    let nested = json!({
        "command_id": "c",
        "data": {
            "body": "discussing \"write_outcome\"",
            "nested": {"write_outcome": "other"}
        }
    })
    .to_string();
    let applied = apply_applied_raw(nested);
    assert!(
        applied.starts_with(r#"{"write_outcome":"applied","#),
        "{applied}"
    );
    assert_eq!(apply_applied_raw(applied.clone()), applied);
    assert_eq!(
        apply_applied_raw("{}".into()),
        r#"{"write_outcome":"applied"}"#
    );
}

#[test]
fn decorate_tool_reply_skips_reserialization_for_unchanged_read_only_calls() {
    let sentinel = "pre-serialized-read-only-sentinel";
    let mut reply = json!({
        "isError": false,
        "content": [{"type": "text", "text": sentinel}],
        "structuredContent": {"items": [1, 2, 3]},
    });
    decorate_tool_reply(
        &mut reply,
        &CallHint {
            tool: "task_list",
            read_only: true,
            args: &json!({"project_id": "proj-1"}),
        },
        OutcomeSpec {
            code: "OPERATION_ACCEPTED".into(),
            write_outcome: json!("applied"),
            retryable: false,
            intent_policy: json!("do_not_retry"),
        },
    );
    assert_eq!(reply["content"][0]["text"], sentinel);
    assert!(reply["structuredContent"].get("write_outcome").is_none());
}
