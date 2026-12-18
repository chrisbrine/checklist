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

/// CL-592: the page scope accepts every project the web reads, up to
/// `MAX_PROJECTS` with 512-byte IDs, in event and cross-project decoders.
#[test]
fn page_scope_accepts_every_project_up_to_the_authorization_ceiling() {
    let ids: Vec<String> = (0..=MAX_PROJECTS)
        .map(|n| format!("{n:04}{}", "p".repeat(508)))
        .collect();
    let scope = |count: usize| json!({"allowed_projects": &ids[..count]}).to_string();
    let change = |id: &str| json!({"project_id": id, "projection": "tickets"}).to_string();
    for count in [33, MAX_PROJECTS] {
        let selected = scope(count);
        assert!(selected.len() <= SCOPE_BYTES);
        let last = &ids[count - 1];
        assert!(decode_change(&change(last), &selected).is_ok(), "{count}");
        assert!(decode_change(&change(&ids[count]), &selected).is_err());
    }
    assert!(decode_change(&change(&ids[0]), &scope(MAX_PROJECTS + 1)).is_err());
}

#[test]
fn change_frame_validates_ticket_delta_entries() {
    let scope = json!({"allowed_projects": ["p1"]}).to_string();
    let ok = json!({
        "project_id": "p1",
        "projection": "tickets",
        "tickets": [{"id": "t-1", "revision": "7"}, {"id": "t-2"}]
    })
    .to_string();
    let decoded: serde_json::Value =
        serde_json::from_str(&decode_change(&ok, &scope).unwrap()).unwrap();
    assert_eq!(decoded["tickets"][0]["id"], "t-1");
    assert_eq!(decoded["tickets"][0]["revision"], "7");
    assert!(decoded["tickets"][1].get("revision").is_none());

    for bad in [
        json!({"project_id": "p1", "projection": "tickets", "tickets": [{"id": "t-1", "revision": "0"}]}),
        json!({"project_id": "p1", "projection": "tickets", "tickets": [{"id": "t-1"}, {"id": "t-1"}]}),
        json!({"project_id": "p1", "projection": "tickets", "tickets": [{"id": ""}]}),
    ] {
        assert!(decode_change(&bad.to_string(), &scope).is_err(), "{bad}");
    }
}

fn active_ticket() -> serde_json::Value {
    json!({"id":"ticket","project_id":"project","key":"CL-1","title":"Title","revision":"3",
      "status_id":"active","status_name":"In progress","status_category":"active","kind":null,
      "readiness":"ready","priority":null,"epic_id":null,"triage_id":null,"planned_assignee":null,
      "actual_assignee":"Claude","waiting_for_resource":"capture window",
      "active_progress":"Building the warm tree","active_progress_truncated":false,
      "tags":[],"archived":false,"updated_at":null,"order":null,"attempt_secret":"private"})
}

fn ticket_page(ticket: &serde_json::Value) -> String {
    json!({"data":{"schema_version":1,"tickets_page":{"project_id":"project",
      "units":[{"kind":"ticket","ticket":ticket}],
      "counts":{"scoped":"1","matched":"1","categories":[{"category":"active","count":"1"}]},
      "facets":{"statuses":[],"tags":[],"epics":[],"triages":[]},
      "has_more":false,"next_cursor":null}}})
    .to_string()
}

const PROJECT: &str = r#"{"project_id":"project"}"#;

/// CL-734: the active attempt's wait and progress reach the row; a cleared wait
/// or progress decodes as absent and private attempt fields stay out.
#[test]
fn active_attempt_wait_and_progress_decode_as_bounded_row_text() {
    let decode = |ticket: &serde_json::Value| -> serde_json::Value {
        let text = decode_rich_tickets(&ticket_page(ticket), PROJECT).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["tickets_page"]["units"][0]
            ["ticket"]
            .clone()
    };
    let present = decode(&active_ticket());
    assert_eq!(present["waiting_for_resource"], "capture window");
    assert_eq!(present["active_progress"], "Building the warm tree");
    assert_eq!(present["active_progress_truncated"], false);
    assert!(present.get("attempt_secret").is_none());
    let mut cleared = active_ticket();
    for field in [
        "waiting_for_resource",
        "active_progress",
        "active_progress_truncated",
    ] {
        cleared.as_object_mut().unwrap().remove(field);
    }
    let cleared = decode(&cleared);
    assert!(cleared["waiting_for_resource"].is_null());
    assert!(cleared["active_progress"].is_null());
    let mut truncated = active_ticket();
    truncated["active_progress"] = json!("é".repeat(200));
    truncated["active_progress_truncated"] = json!(true);
    assert_eq!(decode(&truncated)["active_progress_truncated"], true);
}

#[test]
fn active_attempt_text_refuses_unbounded_blank_or_inconsistent_values() {
    for (field, invalid) in [
        ("waiting_for_resource", json!("w".repeat(201))),
        ("waiting_for_resource", json!(" ")),
        ("active_progress", json!("p".repeat(201))),
        ("active_progress", json!("")),
        ("active_progress", json!(null)),
        ("active_progress_truncated", json!(true)),
        ("active_progress_truncated", json!(null)),
        ("active_progress_truncated", json!("false")),
    ] {
        let mut ticket = active_ticket();
        ticket[field] = invalid;
        assert!(
            decode_rich_tickets(&ticket_page(&ticket), PROJECT).is_err(),
            "{field}"
        );
    }
}
