use super::validation::{ticket_read, validate};
use checklist_store_projects::ReadError;
use serde_json::{Value, json};

#[test]
fn review_prepare_and_task_context_schemas_require_key_fields() {
    for (name, expected) in [
        (
            "review_prepare",
            &[
                "project_id",
                "task_id",
                "review_request_id",
                "target_manifest_id",
                "gate",
                "provider",
            ][..],
        ),
        ("task_context", &["project_id", "task_id"][..]),
        ("review_batch_inputs", &["project_id", "triage_id"][..]),
    ] {
        let def = checklist_api_catalog::named_read_schema(name).unwrap();
        let required: Vec<&str> = def["required"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for field in expected {
            assert!(
                required.contains(field),
                "{name} missing {field}: {required:?}"
            );
        }
    }
}

#[test]
fn task_get_preserves_task_id_versus_key_argument() {
    use checklist_store_core::Error;
    use checklist_store_projects::Read;
    assert!(matches!(
        ticket_read("p", &json!({"task_id": "t-1"})),
        Ok(Read::Ticket("p", "t-1"))
    ));
    assert!(matches!(
        ticket_read("p", &json!({"key": "CL-1"})),
        Ok(Read::TicketKey("p", "CL-1"))
    ));
    assert!(matches!(
        ticket_read("p", &json!({"task_id": "t-1", "key": "CL-1"})),
        Ok(Read::Ticket("p", "t-1"))
    ));
    assert!(matches!(
        ticket_read("p", &json!({})),
        Err(Error::InvalidInput)
    ));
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
    validate(
        "human_request_get",
        &json!({"project_id": "p", "request_id": "r"}),
    )
    .unwrap();
}
