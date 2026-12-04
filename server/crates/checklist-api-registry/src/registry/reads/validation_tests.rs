use super::validation::*;
use serde_json::json;

#[test]
fn named_queries_preserve_literal_plus() {
    let uri = "/?project_id=p&name=one+two".parse().unwrap();
    assert_eq!(
        query_arguments(&uri, "agent_resolve").unwrap()["name"],
        "one+two"
    );
}

#[test]
fn named_queries_accept_repeated_scalar_arrays() {
    let uri = "/?project_id=p&fields=id&fields=title".parse().unwrap();
    assert_eq!(
        query_arguments(&uri, "triage_list").unwrap()["fields"],
        json!(["id", "title"])
    );
}

#[test]
fn named_queries_refuse_repeated_scalars() {
    let uri = "/?project_id=p&project_id=q".parse().unwrap();
    assert!(query_arguments(&uri, "triage_list").is_err());
}

#[test]
fn named_read_families_reject_unknown_fields_and_wrong_types() {
    for method in [
        "storage_status",
        "backup_retention_get",
        "backup_retention_status",
        "review_request_get",
        "task_context",
        "review_context",
        "review_prepare",
        "batch_list",
        "batch_get",
        "review_batch_inputs",
        "project_settings_get",
        "policy_preview",
        "session_list",
        "work_health_get",
        "message_delivery_list",
        "project_list",
        "project_resolve",
        "task_list",
        "task_get",
        "epic_list",
        "triage_list",
        "policy_get",
        "taxonomy_get",
        "relation_list",
        "agent_resolve",
        "diagnostics_summary",
        "source_execution_get",
        "attachment_list",
        "cleanup_job_list",
        "cleanup_job_get",
        "ticket_cleanup_receipts",
        "import_receipt_get",
    ] {
        assert!(schema(method).is_some(), "missing schema {method}");
        assert!(
            validate(method, &json!({"private_raw_field":"private_raw_value"})).is_err(),
            "{method}"
        );
        assert!(
            validate(method, &json!({"project_id":3})).is_err(),
            "{method}"
        );
    }
}

#[test]
fn media_named_reads_have_closed_schemas() {
    let authoring = checklist_store_media_authoring::METHODS
        .iter()
        .filter(|method| method.read())
        .map(|method| method.name());
    let decisions = checklist_store_media_decisions::METHODS
        .iter()
        .filter(|method| method.read())
        .map(|method| method.name());
    for method in authoring.chain(decisions).chain(["media_intake_get"]) {
        assert!(schema(method).is_some(), "missing schema {method}");
        assert!(
            validate(method, &json!({"private_raw_field":true})).is_err(),
            "{method}"
        );
    }
}

#[test]
fn named_array_validation_keeps_registered_object_items() {
    let args = json!({"project_id":"project","round_id":"round","epic_id":"epic","items":[{"item_id":"item"}]});
    assert!(validate("media_rework_preview", &args).is_ok());
    let wrong =
        json!({"project_id":"project","round_id":"round","epic_id":"epic","items":["item"]});
    assert!(validate("media_rework_preview", &wrong).is_err());
}

#[test]
fn disabled_assistant_resolve_checks_current_scope_before_empty_result() {
    let source = include_str!("named.rs");
    let body = source
        .split("async fn disabled_assistant_resolve(")
        .nth(1)
        .unwrap()
        .split("async fn read_workflow(")
        .next()
        .unwrap();
    assert!(body.contains("capability: \"message_send\""));
    assert!(body.find("agent_project_action(").unwrap() < body.find("Ok(json!").unwrap());
    assert!(
        body.contains("args.get(\"name\").is_some() == args.get(\"agent_profile_id\").is_some()")
    );
    assert!(!body.contains("INSERT"));
}
