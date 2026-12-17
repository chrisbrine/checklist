use super::validation::*;
use axum::http::Extensions;
use checklist_api::base::QueryJson;
use checklist_domain::{identity::encode_secret, media_authoring::canonical_query_filter};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};

fn arguments(uri: &str, method: &str) -> Result<Value, ReadError> {
    query_arguments(
        &uri.parse().unwrap(),
        method,
        &mut QueryJson::new(&Extensions::new()),
    )
}

#[test]
fn named_queries_preserve_literal_plus() {
    let uri = "/?project_id=p&name=one+two";
    assert_eq!(arguments(uri, "agent_resolve").unwrap()["name"], "one+two");
}

#[test]
fn named_queries_accept_repeated_scalar_arrays() {
    let uri = "/?project_id=p&fields=id&fields=title";
    assert_eq!(
        arguments(uri, "triage_list").unwrap()["fields"],
        json!(["id", "title"])
    );
}

#[test]
fn named_queries_refuse_repeated_scalars() {
    assert!(arguments("/?project_id=p&project_id=q", "triage_list").is_err());
}

#[test]
fn canonical_compound_reads_match_their_schemas() {
    for (method, wire, field, expected, invalid) in [
        (
            "media_item_page",
            json!({"has_note":true,"list":{"sort":[]}}),
            "filter",
            json!({"has_note":true}),
            json!({"list":true}),
        ),
        (
            "media_item_counts",
            json!({"dispositions":["pending"]}),
            "filter",
            json!({"dispositions":["pending"]}),
            json!({"list":[]}),
        ),
        (
            "media_bulk_selection",
            json!({"list":{},"item_ids":["item"]}),
            "item_ids",
            json!(["item"]),
            json!({"list":{},"item_ids":[false]}),
        ),
        (
            "media_approved_examples",
            json!({"examples":{"enabled":true}}),
            "examples",
            json!({"enabled":true}),
            json!({"examples":[]}),
        ),
        (
            "media_rework_preview",
            json!({"items":[{"item_id":"item"}]}),
            "items",
            json!([{"item_id":"item"}]),
            json!({"items":["item"]}),
        ),
        (
            "review_context",
            json!({"evidence_refs":[{"attachment_id":"attachment"}]}),
            "evidence_refs",
            json!([{"attachment_id":"attachment"}]),
            json!({"evidence_refs":true}),
        ),
    ] {
        let encode = |value| encode_secret(&canonical_query_filter(value).unwrap());
        let get = |value| arguments(&format!("/?project_id=p&filter={}", encode(value)), method);
        let args = get(&wire).unwrap_or_else(|error| panic!("{method}: {error:?}"));
        assert_eq!(args[field], expected, "{method}");
        if let Some(list) = wire.get("list") {
            assert_eq!(&args["list"], list);
        }
        assert!(get(&invalid).is_err(), "{method}");
    }
}

#[test]
fn bulk_selection_item_ids_require_the_compound_parameter() {
    let uri = "/?project_id=p&round_id=r&item_ids=item";
    assert!(arguments(uri, "media_bulk_selection").is_err());
}

#[test]
fn compound_reads_reject_noncanonical_duplicate_and_misplaced_fields() {
    for raw in [
        r#"{ "examples":{} }"#,
        r#"{"examples":{},"examples":{}}"#,
        r#"{"examples":{},"project_id":"p"}"#,
        r#"{"unknown":{}}"#,
        "[]",
    ] {
        let wire = encode_secret(raw.as_bytes());
        let uri = format!("/?project_id=p&filter={wire}");
        assert!(arguments(&uri, "media_approved_examples").is_err(), "{raw}");
    }
    let wire = encode_secret(br#"{"examples":{}}"#);
    let uri = format!("/?project_id=p&filter={wire}&filter={wire}");
    assert!(arguments(&uri, "media_approved_examples").is_err());
    assert!(arguments(&format!("/?project_id=p&filter={wire}"), "agent_resolve").is_err());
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
        "human_request_get",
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
fn deletion_query_accepts_the_next_page_parameters() {
    let args = json!({"project_id":"p","round_id":"r","limit":200,"cursor":"opaque-page"});
    assert!(validate("media_round_deletion_get", &args).is_ok());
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

#[test]
fn review_context_names_missing_and_invalid_arguments() {
    for (args, field) in [
        (json!({"project_id":"p","task_id":"t"}), "review_request_id"),
        (
            json!({"project_id":"p","task_id":"t","review_request_id":3}),
            "review_request_id",
        ),
        (
            json!({"project_id":"p","task_id":"t","review_request_id":""}),
            "review_request_id",
        ),
        (
            json!({"project_id":"p","task_id":"t","review_request_id":"r"}),
            "target_manifest_id",
        ),
        (
            json!({"project_id":"p","task_id":"t","review_request_id":"r","target_manifest_id":"m"}),
            "gate",
        ),
    ] {
        let error = validate("review_context", &args).unwrap_err();
        assert!(
            matches!(error, ReadError::Rule("INVALID_INPUT", details) if details["field"] == field)
        );
    }
    validate("review_context", &json!({
        "project_id":"p","task_id":"t","review_request_id":"r","target_manifest_id":"m","gate":"code"
    })).unwrap();
}

#[test]
fn review_prepare_and_task_context_name_missing_and_invalid_arguments() {
    for (method, args, field) in [
        ("review_prepare", json!({"project_id":"p","task_id":"t","provider":"codex"}), "review_request_id"),
        ("review_prepare", json!({"project_id":"p","task_id":"t","target_manifest_id":"m","gate":"review","expected_revision":4}), "review_request_id"),
        ("review_prepare", json!({"project_id":"p","task_id":"t","review_request_id":"r"}), "target_manifest_id"),
        ("review_prepare", json!({"project_id":"p","task_id":"t","review_request_id":"r","target_manifest_id":"m","gate":"review"}), "provider"),
        ("review_prepare", json!({"project_id":"p","task_id":"t","review_request_id":"r","target_manifest_id":"m","gate":"review","provider":""}), "provider"),
        ("task_context", json!({"project_id":"p"}), "task_id"),
        ("review_batch_inputs", json!({"project_id":"p"}), "triage_id"),
    ] {
        let error = validate(method, &args).unwrap_err();
        assert!(
            matches!(error, ReadError::Rule("INVALID_INPUT", ref details)
                if details["field"] == field && details["expected"].is_string()),
            "{method} {args}: {error:?}"
        );
    }
    validate("review_prepare", &json!({
        "project_id":"p","task_id":"t","review_request_id":"r",
        "target_manifest_id":"m","gate":"review","provider":"codex","expected_revision":4
    })).unwrap();
    for (name, expected) in [
        ("review_prepare", &["project_id","task_id","review_request_id","target_manifest_id","gate","provider"][..]),
        ("task_context", &["project_id","task_id"][..]),
        ("review_batch_inputs", &["project_id","triage_id"][..]),
    ] {
        let def = super::super::mcp::named_read_schema(name).unwrap();
        let required: Vec<&str> = def["required"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
        for field in expected {
            assert!(required.contains(field), "{name} missing {field}: {required:?}");
        }
    }
}

#[test]
fn task_get_preserves_task_id_versus_key_argument() {
    use checklist_store_core::Error;
    use checklist_store_projects::Read;
    assert!(matches!(ticket_read("p", &json!({"task_id": "t-1"})), Ok(Read::Ticket("p", "t-1"))));
    assert!(matches!(ticket_read("p", &json!({"key": "CL-1"})), Ok(Read::TicketKey("p", "CL-1"))));
    assert!(matches!(ticket_read("p", &json!({"task_id": "t-1", "key": "CL-1"})), Ok(Read::Ticket("p", "t-1"))));
    assert!(matches!(ticket_read("p", &json!({})), Err(Error::InvalidInput)));
}

#[test]
fn human_request_get_requires_project_and_request_identifiers() {
    for (args, field) in [
        (json!({"project_id": "p"}), "request_id"),
        (json!({"request_id": "r"}), "project_id"),
        (json!({"project_id": "p", "request_id": 7}), "request_id"),
    ] {
        let error = validate("human_request_get", &args).unwrap_err();
        assert!(matches!(error, ReadError::Rule("INVALID_INPUT", ref d) if d["field"] == field));
    }
    validate("human_request_get", &json!({"project_id": "p", "request_id": "r"})).unwrap();
}
