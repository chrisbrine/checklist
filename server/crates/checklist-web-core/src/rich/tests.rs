use super::*;
use serde_json::json;

const TICKET: &str = r#"{"project_id":"project","parent_id":"ticket"}"#;

fn attachment() -> serde_json::Value {
    json!({"id":"attachment","project_id":"project","task_id":"ticket","version":"9007199254740993",
      "sha256":"a".repeat(64),"media_type":"image/png","display_name":"Image","preview_available":true,
      "availability":"available","hold_id":"private"})
}

fn attachments(rows: &[serde_json::Value]) -> String {
    json!({"data":{"schema_version":1,"project_id":"project","parent_id":"ticket",
         "rows":rows,"has_more":false,"next_cursor":null}})
    .to_string()
}

#[test]
fn exact_versions_survive_and_injected_fields_are_dropped() {
    let result = decode_ticket_attachments(&attachments(&[attachment()]), TICKET).unwrap();
    assert!(result.contains("\"9007199254740993\""));
    assert!(!result.contains("private"));
}

#[test]
fn refuses_different_ancestry_malformed_versions_and_digests() {
    for (field, invalid) in [
        ("project_id", json!("foreign")),
        ("task_id", json!("different-ticket")),
        ("version", json!(10)),
        ("version", json!("01")),
        ("version", json!("9223372036854775808")),
        ("sha256", json!("A".repeat(64))),
    ] {
        let mut row = attachment();
        row[field] = invalid;
        assert!(
            decode_ticket_attachments(&attachments(&[row]), TICKET).is_err(),
            "{field}"
        );
    }
}

#[test]
fn rejects_duplicate_scope_and_row_identity_and_wrong_pagination() {
    let body = attachments(&[attachment()]);
    let duplicate = body.replace(
        "\"schema_version\":1",
        "\"schema_version\":1,\"schema_version\":1",
    );
    assert!(decode_ticket_attachments(&duplicate, TICKET).is_err());
    let duplicate = attachments(&[attachment(), attachment()]);
    assert!(decode_ticket_attachments(&duplicate, TICKET).is_err());
    assert!(
        decode_ticket_attachments(
            &body.replace("\"has_more\":false", "\"has_more\":true"),
            TICKET
        )
        .is_err()
    );
    let deep = body.replace("\"hold_id\":", "\"$serde_json::private::Number\":");
    assert!(decode_ticket_attachments(&deep, TICKET).is_err());
}

#[test]
fn review_findings_require_scoped_parents_on_continuation_pages() {
    let mut row = json!({
        "kind":"finding","id":"finding","project_id":"project","task_id":"ticket",
        "revision":"9223372036854775807","gate":"review","request_id":"gate",
        "manifest_id":"manifest","sha256":"a".repeat(64),
        "severity":"high","disposition":"open","text":"Finding"
    });
    assert!(decode_ticket_review(&attachments(std::slice::from_ref(&row)), TICKET).is_err());
    row["parent_gate"] = json!({
        "id":"gate","project_id":"project","task_id":"ticket","gate":"review",
        "manifest_id":"manifest","sha256":"a".repeat(64)
    });
    assert!(decode_ticket_review(&attachments(std::slice::from_ref(&row)), TICKET).is_ok());
    for (field, expected) in [
        ("project_id", "project"),
        ("task_id", "ticket"),
        ("id", "gate"),
    ] {
        row["parent_gate"][field] = json!("foreign");
        assert!(decode_ticket_review(&attachments(std::slice::from_ref(&row)), TICKET).is_err());
        row["parent_gate"][field] = json!(expected);
    }
}
