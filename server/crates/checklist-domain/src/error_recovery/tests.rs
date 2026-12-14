use super::*;
use serde_json::json;

#[test]
fn classifies_all_six_write_outcomes() {
    assert_eq!(
        write_outcome(None, Some("succeeded"), &json!({}), false),
        WriteOutcome::Applied
    );
    assert_eq!(
        write_outcome(None, Some("accepted"), &json!({}), false),
        WriteOutcome::Accepted
    );
    assert_eq!(
        write_outcome(
            Some("COMMAND_OUTCOME_UNKNOWN"),
            Some("unknown"),
            &json!({}),
            true
        ),
        WriteOutcome::Unknown
    );
    assert_eq!(
        write_outcome(
            Some("REVISION_CONFLICT"),
            Some("rejected"),
            &json!({"current_revision": 4}),
            true
        ),
        WriteOutcome::StaleInputs
    );
    assert_eq!(
        write_outcome(
            Some("INVALID_INPUT"),
            None,
            &json!({"field": "project_id"}),
            true
        ),
        WriteOutcome::RejectedBeforeExecution
    );
    assert_eq!(
        write_outcome(Some("IDEMPOTENCY_CONFLICT"), None, &json!({}), true),
        WriteOutcome::TerminalFailure
    );
}

#[test]
fn distinguishes_interrupted_and_unavailable_receipt_outcomes() {
    assert_eq!(
        write_outcome(
            Some("OPERATION_INTERRUPTED"),
            Some("rejected"),
            &json!({"recoverable": true}),
            true,
        ),
        WriteOutcome::RejectedBeforeExecution
    );
    assert_eq!(
        write_outcome(
            Some("OPERATION_INTERRUPTED"),
            Some("unknown"),
            &json!({"recoverable": true}),
            true,
        ),
        WriteOutcome::Unknown
    );
    assert_eq!(
        write_outcome(
            Some("OPERATION_INTERRUPTED"),
            Some("rejected"),
            &json!({"recoverable": false}),
            true,
        ),
        WriteOutcome::TerminalFailure
    );
    assert_eq!(
        write_outcome(
            Some("OPERATION_RESTORED"),
            Some("rejected"),
            &json!({"recoverable": false}),
            true,
        ),
        WriteOutcome::TerminalFailure
    );
    assert_eq!(
        write_outcome(
            Some("RECEIPT_UNAVAILABLE"),
            Some("succeeded"),
            &json!({"reason": "result_too_large", "retryable": false}),
            true,
        ),
        WriteOutcome::Applied
    );
    assert_eq!(
        write_outcome(
            Some("RECEIPT_UNAVAILABLE"),
            None,
            &json!({"reason": "output_busy", "retryable": true}),
            true,
        ),
        WriteOutcome::Unknown
    );
}

#[test]
fn intent_policy_separates_reuse_reconcile_and_new_intent() {
    assert_eq!(
        intent_policy(
            "OPERATION_INTERRUPTED",
            WriteOutcome::RejectedBeforeExecution,
            &json!({"recoverable": true}),
            true,
        ),
        (true, IntentPolicy::ReuseOriginalIntent)
    );
    assert_eq!(
        intent_policy(
            "OPERATION_INTERRUPTED",
            WriteOutcome::Unknown,
            &json!({"recoverable": true}),
            true,
        ),
        (true, IntentPolicy::ReconcileOriginalIntent)
    );
    assert_eq!(
        intent_policy(
            "REVISION_CONFLICT",
            WriteOutcome::StaleInputs,
            &json!({"current_revision": 2}),
            true,
        ),
        (true, IntentPolicy::NewIntentAfterChange)
    );
    assert_eq!(
        intent_policy(
            "FORBIDDEN",
            WriteOutcome::RejectedBeforeExecution,
            &json!({}),
            false
        ),
        (false, IntentPolicy::DoNotRetry)
    );
    assert_eq!(
        intent_policy(
            "OPERATION_ACCEPTED",
            WriteOutcome::Accepted,
            &json!({}),
            true
        ),
        (true, IntentPolicy::WaitForOperation)
    );
}

#[test]
fn client_decorator_shapes_unknown_and_changed_intent_and_stays_idempotent() {
    let cmd = "11111111-1111-4111-8111-111111111111";
    let unknown = decorate_client_reply(
        json!({"jsonrpc":"2.0","id":1,"result":{"isError":true,"structuredContent":{
            "command_id":cmd,"command_outcome":"unknown",
            "error":{"code":"COMMAND_OUTCOME_UNKNOWN","message":"unknown","details":{}}
        }}}),
        Some(cmd),
    );
    let data = &unknown["result"]["structuredContent"];
    assert_eq!(data["write_outcome"], "unknown");
    assert_eq!(
        data["recovery"]["retry"]["intent_policy"],
        "reconcile_original_intent"
    );
    assert_eq!(data["recovery"]["next_action"]["tool"], "command_status");
    assert_eq!(
        data["recovery"]["next_action"]["arguments"],
        json!({"command_id": cmd})
    );

    let changed = decorate_client_reply(
        json!({"jsonrpc":"2.0","id":2,"result":{"isError":true,"structuredContent":{
            "error":{"code":"INVALID_INPUT","message":"retry must use the original tool and arguments","details":{}}
        }}}),
        None,
    );
    let cdata = &changed["result"]["structuredContent"];
    assert_eq!(cdata["write_outcome"], "rejected_before_execution");
    assert_eq!(cdata["recovery"]["affected"]["field"], "command_id");
    assert!(
        cdata["recovery"]["retry"]["advice"]
            .as_str()
            .unwrap()
            .contains("omit command_id")
    );

    let server_decorated = json!({"jsonrpc":"2.0","id":3,"result":{"isError":true,"structuredContent":{
        "write_outcome":"stale_inputs","recovery":{"code":"REVISION_CONFLICT"},
        "error":{"code":"REVISION_CONFLICT","details":{"current_revision":4}}
    }}});
    assert_eq!(
        decorate_client_reply(server_decorated.clone(), None),
        server_decorated
    );
}
