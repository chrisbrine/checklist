use super::*;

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
    assert_eq!(
        body["reconciliation"]["next_read"]["tool"],
        "command_status"
    );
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
        assert_eq!(
            rec["stop_condition"]["reason"], "reconcile_before_retry",
            "{code}"
        );
        assert_eq!(rec["next_read"]["tool"], "command_status", "{code}");
    }
}

#[test]
fn fenced_and_continuity_unproved_classify_as_service_unavailable() {
    let with_cmd = sample_ctx();
    let with_op = ReconciliationContext {
        command_id: None,
        ..sample_ctx()
    };
    let unscoped = ReconciliationContext {
        command_id: None,
        operation_id: None,
        ..sample_ctx()
    };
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
            assert_eq!(
                rec["stop_condition"]["stop"], false,
                "{code}/{expected_tool}"
            );
            assert_eq!(
                rec["stop_condition"]["reason"], "service_unavailable",
                "{code}/{expected_tool}"
            );
            assert_eq!(
                rec["next_read"]["tool"], expected_tool,
                "{code}/{expected_tool}"
            );
        }
    }
}
