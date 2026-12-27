//! Integration-tool schema validation regressions (`CL-755`).

use super::{arguments, validate};
use checklist_store_projects::ReadError;
use serde_json::json;

#[test]
fn external_item_get_accepts_boolean_refresh_and_rejects_string() {
    for refresh in [true, false] {
        validate(
            "external_item_get",
            &json!({"project_id": "proj-1", "task_id": "t-1", "refresh": refresh}),
        )
        .unwrap();
    }
    let err = validate(
        "external_item_get",
        &json!({"project_id": "proj-1", "task_id": "t-1", "refresh": "true"}),
    )
    .unwrap_err();
    assert!(
        matches!(err, ReadError::Rule("INVALID_INPUT", ref details)
            if details["field"] == "refresh" && details["expected"] == "boolean"),
        "unexpected error: {err:?}"
    );
    assert_eq!(
        arguments(
            "/?project_id=proj-1&task_id=t-1&refresh=true",
            "external_item_get"
        )
        .unwrap()["refresh"],
        json!(true)
    );
    assert_eq!(
        arguments(
            "/?project_id=proj-1&task_id=t-1&refresh=false",
            "external_item_get"
        )
        .unwrap()["refresh"],
        json!(false)
    );
}
