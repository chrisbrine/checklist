mod infrastructure;

use super::*;
use serde_json::json;

const CMD: &str = "11111111-1111-4111-8111-111111111111";
const OP: &str = "22222222-2222-4222-8222-222222222222";

fn sample_ctx() -> ReconciliationContext<'static> {
    ReconciliationContext {
        method: Some("task_edit"),
        project_id: Some("proj-1"),
        command_id: Some(CMD),
        operation_id: Some(OP),
        audience: Some("agent"),
    }
}

#[test]
fn covers_applied_and_queued_outcomes() {
    let ctx = sample_ctx();
    let mut applied = json!({"command_id": CMD, "command_outcome": "succeeded", "data": {"id": "task-9", "revision": 2}});
    decorate_receipt_wire(&mut applied, &ctx, None);
    let rec = &applied["reconciliation"];
    assert_eq!(rec["outcome"], "applied");
    assert_eq!(rec["definitive"], true);
    assert_eq!(rec["method"], "task_edit");
    assert_eq!(rec["project_id"], "proj-1");
    assert_eq!(rec["identity_scope"], json!({"audience": "agent"}));
    assert_eq!(rec["next_read"]["tool"], "task_context");
    assert_eq!(rec["next_read"]["arguments"]["task_id"], "task-9");
    assert_eq!(rec["stop_condition"]["stop"], true);
    assert_eq!(rec["stop_condition"]["reason"], "terminal_applied");

    let mut queued = json!({"command_id": CMD, "operation_id": OP, "command_outcome": "accepted", "data": {"id": OP, "state": "queued", "revision": 1}});
    decorate_receipt_wire(&mut queued, &ctx, None);
    assert_eq!(queued["reconciliation"]["outcome"], "queued");
    assert_eq!(queued["reconciliation"]["definitive"], false);
    assert_eq!(
        queued["reconciliation"]["next_read"]["tool"],
        "operation_wait"
    );
    assert_eq!(
        queued["reconciliation"]["stop_condition"]["reason"],
        "await_terminal"
    );
}

#[test]
fn covers_running_and_uncertain_outcomes() {
    let ctx = sample_ctx();
    let mut running = json!({"command_id": CMD, "operation_id": OP, "command_outcome": "accepted", "data": {"id": OP, "state": "running", "revision": 2}});
    decorate_receipt_wire(&mut running, &ctx, None);
    assert_eq!(running["reconciliation"]["outcome"], "accepted");
    assert_eq!(running["reconciliation"]["definitive"], false);
    assert_eq!(
        running["reconciliation"]["next_read"]["tool"],
        "operation_wait"
    );

    let mut uncertain = json!({"command_id": CMD, "command_outcome": "unknown", "error": {"code": "COMMAND_OUTCOME_UNKNOWN", "details": {}}});
    decorate_receipt_wire(&mut uncertain, &ctx, None);
    assert_eq!(uncertain["reconciliation"]["outcome"], "uncertain");
    assert_eq!(uncertain["reconciliation"]["definitive"], false);
    assert_eq!(
        uncertain["reconciliation"]["next_read"]["tool"],
        "command_status"
    );
    assert_eq!(
        uncertain["reconciliation"]["stop_condition"]["reason"],
        "reconcile_before_retry"
    );
}

#[test]
fn covers_expired_failed_and_unavailable_outcomes() {
    let ctx = sample_ctx();
    let mut expired = json!({"error": {"code": "COMMAND_RESULT_EXPIRED", "details": {}}});
    attach_http_error(&mut expired, "COMMAND_RESULT_EXPIRED", &ctx);
    assert_eq!(expired["reconciliation"]["outcome"], "expired");
    assert_eq!(expired["reconciliation"]["definitive"], false);
    assert_eq!(expired["reconciliation"]["method"], "task_edit");
    assert_eq!(expired["reconciliation"]["next_read"]["tool"], "task_list");
    assert_eq!(
        expired["reconciliation"]["stop_condition"]["reason"],
        "receipt_expired"
    );

    let mut failed = json!({"command_id": CMD, "command_outcome": "rejected", "error": {"code": "REVISION_CONFLICT", "details": {"current_revision": 4}}});
    decorate_receipt_wire(&mut failed, &ctx, None);
    assert_eq!(failed["reconciliation"]["outcome"], "failed");
    assert_eq!(failed["reconciliation"]["definitive"], true);
    assert_eq!(
        failed["reconciliation"]["stop_condition"]["reason"],
        "terminal_failed"
    );

    let mut restored = json!({"command_id": CMD, "operation_id": OP, "command_outcome": "rejected", "error": {"code": "OPERATION_RESTORED", "details": {"recoverable": false}}});
    decorate_receipt_wire(&mut restored, &ctx, None);
    assert_eq!(restored["reconciliation"]["outcome"], "unavailable");
    assert_eq!(restored["reconciliation"]["definitive"], false);
    assert_eq!(
        restored["reconciliation"]["stop_condition"]["reason"],
        "receipt_unavailable"
    );
}

#[test]
fn method_aware_reads_cover_work_message_and_attachment_add() {
    let cases = [
        ("work_claim", json!({"task_id": "CL-12"}), "task_context"),
        (
            "work_submit",
            json!({"task": {"id": "CL-13"}}),
            "task_context",
        ),
        ("task_create", json!({"id": "CL-14"}), "task_context"),
        (
            "work_checkpoint",
            json!({"ticket": {"id": "CL-15"}}),
            "task_context",
        ),
        ("message_send", json!({"id": "msg-1"}), "session_inbox"),
        (
            "attachment_add",
            json!({"id": "att-1", "task_id": "CL-16"}),
            "attachment_list",
        ),
    ];
    for (method, payload, expected_tool) in cases {
        let ctx = ReconciliationContext {
            method: Some(method),
            project_id: Some("proj-1"),
            command_id: Some(CMD),
            operation_id: None,
            audience: Some("owner"),
        };
        let mut wire = json!({
            "command_id": CMD,
            "command_outcome": "succeeded",
            "data": payload
        });
        decorate_receipt_wire(&mut wire, &ctx, None);
        assert_eq!(
            wire["reconciliation"]["next_read"]["tool"], expected_tool,
            "{method}"
        );
        assert_eq!(wire["reconciliation"]["method"], method);
        assert_eq!(
            wire["reconciliation"]["identity_scope"]["audience"],
            "owner"
        );
    }
}

#[test]
fn recoverable_interrupted_and_wait_busy_route_safely_without_leaks() {
    let ctx = ReconciliationContext {
        method: Some("attachment_add"),
        project_id: Some("proj-1"),
        command_id: Some(CMD),
        operation_id: Some(OP),
        audience: Some("agent"),
    };
    let mut rec_int = json!({
        "command_id": CMD, "operation_id": OP, "command_outcome": "rejected",
        "error": {"code": "OPERATION_INTERRUPTED", "details": {"recoverable": true}}
    });
    let ar = json!({"resume_stage": "unstarted", "resumable": true});
    decorate_receipt_wire(&mut rec_int, &ctx, Some(ar.clone()));
    assert_eq!(rec_int["attachment_recovery"], ar);
    assert_eq!(rec_int["error"]["details"]["attachment_recovery"], ar);
    assert_eq!(rec_int["reconciliation"]["outcome"], "failed");
    assert_eq!(rec_int["reconciliation"]["definitive"], false);
    assert_eq!(
        rec_int["reconciliation"]["next_read"]["tool"],
        "command_status"
    );

    let mut bare_int = json!({"error": {"code": "OPERATION_INTERRUPTED", "details": {}}});
    attach_http_error(&mut bare_int, "OPERATION_INTERRUPTED", &ctx);
    assert_eq!(bare_int["reconciliation"]["outcome"], "uncertain");
    assert_eq!(bare_int["reconciliation"]["definitive"], false);
    assert_eq!(bare_int["reconciliation"]["stop_condition"]["stop"], false);
    assert_eq!(
        bare_int["reconciliation"]["next_read"]["tool"],
        "command_status"
    );

    let mut busy = json!({"error": {"code": "OPERATION_WAIT_BUSY", "details": {}}});
    attach_http_error(&mut busy, "OPERATION_WAIT_BUSY", &ctx);
    assert_eq!(busy["reconciliation"]["outcome"], "accepted");
    assert_eq!(busy["reconciliation"]["next_read"]["tool"], "operation_get");
}

#[test]
fn foreign_not_found_and_forbidden_omit_project_scope_and_credentials() {
    let ctx = ReconciliationContext {
        method: Some("task_edit"),
        project_id: Some("secret-foreign-proj"),
        command_id: Some(CMD),
        operation_id: Some(OP),
        audience: audience_of("agent.access.secret-token-value"),
    };
    for code in ["NOT_FOUND", "FORBIDDEN"] {
        let mut body = json!({"error": {"code": code, "details": {}}});
        attach_http_error(&mut body, code, &ctx);
        let rec = &body["reconciliation"];
        assert_eq!(rec["outcome"], "unavailable", "{code}");
        assert_eq!(rec["definitive"], false, "{code}");
        assert!(rec.get("project_id").is_none(), "{code}");
        assert!(rec.get("method").is_none(), "{code}");
        assert!(rec.get("command_id").is_none(), "{code}");
        assert_eq!(rec["identity_scope"], json!({"audience": "agent"}));
        let wire = rec.to_string();
        assert!(!wire.contains("secret-foreign-proj"), "{code}");
        assert!(!wire.contains("secret-token-value"), "{code}");
    }
}

#[test]
fn splice_raw_receipt_attaches_reconciliation_within_budget() {
    let ctx = ReconciliationContext {
        method: Some("message_send"),
        project_id: Some("proj-1"),
        command_id: Some(CMD),
        operation_id: None,
        audience: Some("agent"),
    };
    let raw = format!(
        "{{\"command_id\":\"{CMD}\",\"command_outcome\":\"succeeded\",\"data\":{{\"id\":\"m1\"}}}}"
    );
    let spliced = splice_raw_receipt(raw.clone(), &ctx, 4096);
    let parsed: Value = serde_json::from_str(&spliced).expect("valid spliced json");
    assert_eq!(parsed["reconciliation"]["outcome"], "applied");
    assert_eq!(
        parsed["reconciliation"]["next_read"]["tool"],
        "session_inbox"
    );
    assert_eq!(splice_raw_receipt(spliced.clone(), &ctx, 4096), spliced);
    assert_eq!(splice_raw_receipt(raw.clone(), &ctx, raw.len() + 4), raw);

    // Nested string or object containing "reconciliation": must not block top-level splice.
    let nested = format!(
        "{{\"command_id\":\"{CMD}\",\"command_outcome\":\"succeeded\",\"data\":{{\"body\":\"\\\"reconciliation\\\": ok\",\"nested\":{{\"reconciliation\":{{}}}}}}}}"
    );
    let spliced_nested = splice_raw_receipt(nested, &ctx, 4096);
    let parsed_nested: Value = serde_json::from_str(&spliced_nested).expect("valid spliced nested");
    assert_eq!(parsed_nested["reconciliation"]["outcome"], "applied");
    assert_eq!(
        splice_raw_receipt(spliced_nested.clone(), &ctx, 4096),
        spliced_nested
    );
}

#[test]
fn operation_not_found_reconciliation_routes_to_command_status() {
    let ctx = ReconciliationContext {
        method: None,
        project_id: Some("proj-1"),
        command_id: None,
        operation_id: Some(OP),
        audience: Some("agent"),
    };
    let mut body = json!({"error": {"code": "OPERATION_NOT_FOUND", "details": {}}});
    attach_http_error(&mut body, "OPERATION_NOT_FOUND", &ctx);
    let rec = &body["reconciliation"];
    assert_eq!(rec["outcome"], "uncertain");
    assert_eq!(rec["definitive"], false);
    assert_eq!(rec["stop_condition"]["stop"], false);
    assert_eq!(rec["stop_condition"]["reason"], "reconcile_before_retry");
    assert!(
        rec["stop_condition"]["action"]
            .as_str()
            .unwrap()
            .contains("command_status")
    );
    assert_eq!(rec["next_read"]["tool"], "command_status");
    assert_eq!(
        rec["next_read"]["arguments"],
        json!({"command_id": OP, "project_id": "proj-1"})
    );
}
