use super::*;
use serde_json::json;

const CMD: &str = "11111111-1111-4111-8111-111111111111";
const OP: &str = "22222222-2222-4222-8222-222222222222";

fn sample_ctx() -> ReconciliationContext<'static> {
    ReconciliationContext {
        method: Some("task_edit"), project_id: Some("proj-1"),
        command_id: Some(CMD), operation_id: Some(OP), audience: Some("agent"),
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
    assert_eq!(queued["reconciliation"]["next_read"]["tool"], "operation_wait");
    assert_eq!(queued["reconciliation"]["stop_condition"]["reason"], "await_terminal");
}

#[test]
fn covers_running_and_uncertain_outcomes() {
    let ctx = sample_ctx();
    let mut running = json!({"command_id": CMD, "operation_id": OP, "command_outcome": "accepted", "data": {"id": OP, "state": "running", "revision": 2}});
    decorate_receipt_wire(&mut running, &ctx, None);
    assert_eq!(running["reconciliation"]["outcome"], "accepted");
    assert_eq!(running["reconciliation"]["definitive"], false);
    assert_eq!(running["reconciliation"]["next_read"]["tool"], "operation_wait");

    let mut uncertain = json!({"command_id": CMD, "command_outcome": "unknown", "error": {"code": "COMMAND_OUTCOME_UNKNOWN", "details": {}}});
    decorate_receipt_wire(&mut uncertain, &ctx, None);
    assert_eq!(uncertain["reconciliation"]["outcome"], "uncertain");
    assert_eq!(uncertain["reconciliation"]["definitive"], false);
    assert_eq!(uncertain["reconciliation"]["next_read"]["tool"], "command_status");
    assert_eq!(uncertain["reconciliation"]["stop_condition"]["reason"], "reconcile_before_retry");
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
    assert_eq!(expired["reconciliation"]["stop_condition"]["reason"], "receipt_expired");

    let mut failed = json!({"command_id": CMD, "command_outcome": "rejected", "error": {"code": "REVISION_CONFLICT", "details": {"current_revision": 4}}});
    decorate_receipt_wire(&mut failed, &ctx, None);
    assert_eq!(failed["reconciliation"]["outcome"], "failed");
    assert_eq!(failed["reconciliation"]["definitive"], true);
    assert_eq!(failed["reconciliation"]["stop_condition"]["reason"], "terminal_failed");

    let mut restored = json!({"command_id": CMD, "operation_id": OP, "command_outcome": "rejected", "error": {"code": "OPERATION_RESTORED", "details": {"recoverable": false}}});
    decorate_receipt_wire(&mut restored, &ctx, None);
    assert_eq!(restored["reconciliation"]["outcome"], "unavailable");
    assert_eq!(restored["reconciliation"]["definitive"], false);
    assert_eq!(restored["reconciliation"]["stop_condition"]["reason"], "receipt_unavailable");
}

#[test]
fn method_aware_reads_cover_work_message_and_attachment_add() {
    let cases = [
        ("work_claim", json!({"task_id": "CL-12"}), "task_context"),
        ("work_submit", json!({"task": {"id": "CL-13"}}), "task_context"),
        ("task_create", json!({"id": "CL-14"}), "task_context"),
        ("work_checkpoint", json!({"ticket": {"id": "CL-15"}}), "task_context"),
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
        assert_eq!(wire["reconciliation"]["next_read"]["tool"], expected_tool, "{method}");
        assert_eq!(wire["reconciliation"]["method"], method);
        assert_eq!(wire["reconciliation"]["identity_scope"]["audience"], "owner");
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
    assert_eq!(rec_int["reconciliation"]["next_read"]["tool"], "command_status");

    let mut bare_int = json!({"error": {"code": "OPERATION_INTERRUPTED", "details": {}}});
    attach_http_error(&mut bare_int, "OPERATION_INTERRUPTED", &ctx);
    assert_eq!(bare_int["reconciliation"]["outcome"], "uncertain");
    assert_eq!(bare_int["reconciliation"]["definitive"], false);
    assert_eq!(bare_int["reconciliation"]["stop_condition"]["stop"], false);
    assert_eq!(bare_int["reconciliation"]["next_read"]["tool"], "command_status");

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
fn lock_contention_helpers_classify_55p03_40001_and_40p01() {
    for state in ["55P03", "40001", "40P01"] {
        assert!(is_lock_contention(Some(state)), "{state}");
    }
    for state in [None, Some("23505"), Some("57014")] {
        assert!(!is_lock_contention(state), "{state:?}");
    }
    let details = lock_contention_details();
    assert_eq!(details["reason"], "lock_contention");
    assert_eq!(details["retryable"], true);
    assert_eq!(details["retry_after_ms"], 500);
    assert_eq!(details["lookup_tool"], "command_status");
    let mut body = json!({
        "command_id": CMD,
        "command_outcome": "unknown",
        "error": {"code": "STORE_UNAVAILABLE", "details": details}
    });
    let ctx = ReconciliationContext {
        method: Some("task_edit"),
        project_id: Some("proj-1"),
        command_id: Some(CMD),
        operation_id: None,
        audience: Some("agent"),
    };
    attach_http_error(&mut body, "STORE_UNAVAILABLE", &ctx);
    assert_eq!(body["reconciliation"]["outcome"], "uncertain");
    assert_eq!(body["reconciliation"]["next_read"]["tool"], "command_status");
}

#[test]
fn transient_infrastructure_errors_classify_as_uncertain() {
    let ctx = sample_ctx();
    for code in [
        "STORE_UNAVAILABLE",
        "CHECKLIST_UNAVAILABLE",
        "PROJECTION_BUSY",
        "MCP_SESSIONS_BUSY",
    ] {
        let mut body = json!({"error": {"code": code, "details": {}}});
        attach_http_error(&mut body, code, &ctx);
        let rec = &body["reconciliation"];
        assert_eq!(rec["outcome"], "uncertain", "{code}");
        assert_eq!(rec["definitive"], false, "{code}");
        assert_eq!(rec["stop_condition"]["stop"], false, "{code}");
        assert_eq!(rec["stop_condition"]["reason"], "reconcile_before_retry", "{code}");
        assert_eq!(rec["next_read"]["tool"], "command_status", "{code}");
    }
}

#[test]
fn fenced_and_continuity_unproved_classify_as_service_unavailable() {
    let with_cmd = sample_ctx();
    let with_op = ReconciliationContext { command_id: None, ..sample_ctx() };
    let unscoped = ReconciliationContext { command_id: None, operation_id: None, ..sample_ctx() };
    for code in ["STORE_FENCED", "STORE_CONTINUITY_UNPROVED"] {
        for (ctx, expected_tool) in [
            (&with_cmd, "command_status"),
            (&with_op, "operation_get"),
            (&unscoped, "service_info"),
        ] {
            let mut body = json!({"error": {"code": code, "details": {}}});
            attach_http_error(&mut body, code, ctx);
            let rec = &body["reconciliation"];
            assert_eq!(rec["outcome"], "unavailable", "{code}/{expected_tool}");
            assert_ne!(rec["outcome"], "failed", "{code}/{expected_tool}");
            assert_eq!(rec["definitive"], false, "{code}/{expected_tool}");
            assert_eq!(rec["stop_condition"]["stop"], false, "{code}/{expected_tool}");
            assert_eq!(rec["stop_condition"]["reason"], "service_unavailable", "{code}/{expected_tool}");
            assert_eq!(rec["next_read"]["tool"], expected_tool, "{code}/{expected_tool}");
        }
    }
}

#[test]
fn splice_raw_receipt_attaches_reconciliation_within_budget() {
    let ctx = ReconciliationContext {
        method: Some("message_send"), project_id: Some("proj-1"),
        command_id: Some(CMD), operation_id: None, audience: Some("agent"),
    };
    let raw = format!("{{\"command_id\":\"{CMD}\",\"command_outcome\":\"succeeded\",\"data\":{{\"id\":\"m1\"}}}}");
    let spliced = splice_raw_receipt(raw.clone(), &ctx, 4096);
    let parsed: Value = serde_json::from_str(&spliced).expect("valid spliced json");
    assert_eq!(parsed["reconciliation"]["outcome"], "applied");
    assert_eq!(parsed["reconciliation"]["next_read"]["tool"], "session_inbox");
    assert_eq!(splice_raw_receipt(spliced.clone(), &ctx, 4096), spliced);
    assert_eq!(splice_raw_receipt(raw.clone(), &ctx, raw.len() + 4), raw);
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
