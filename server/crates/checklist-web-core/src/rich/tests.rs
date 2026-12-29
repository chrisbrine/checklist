use super::*;
use crate::protocol::MAX_PROJECTS;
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

/// CL-825: an older server sends neither the places of the files nor the review, and a newer one
/// may send more than this page knows.
#[test]
fn media_rows_accept_older_and_newer_servers_and_refuse_wrong_reviews() {
    let scope = json!({"allowed_projects": ["p1"]}).to_string();
    let page = |row: &serde_json::Value| {
        json!({"data":{"schema_version":1,"project_id":null,"rows":[row],"open_count":"1",
            "snoozed_count":"0","answered_count":"0","has_more":false,"next_cursor":null}})
        .to_string()
    };
    let old = json!({"id":"i1","project_id":"p1","task_id":null,"revision":"1","form_revision":"1",
        "kind":"media","target_id":"t1","round_id":"r1","title":"Take 1","status":"open",
        "blocking":false,"created_at":"2026-12-22T00:00:00Z","originals":[{"reference_id":"o1",
        "version":"1","sha256":"a".repeat(64),"filename":"take.mp4","size":"9"}]});
    let decoded = |row: &serde_json::Value| -> serde_json::Value {
        serde_json::from_str(&decode_needs_you(&page(row), &scope).unwrap()).unwrap()
    };
    assert!(decoded(&old)["rows"][0].get("review").is_none());
    assert!(decoded(&old)["review_count"].is_null());
    let counted = |count: &str| {
        let mut counted: serde_json::Value = serde_json::from_str(&page(&old)).unwrap();
        counted["data"]["review_count"] = json!(count);
        counted["data"]["review_type_count"] = json!("2");
        decode_needs_you(&counted.to_string(), &scope)
    };
    let shown: serde_json::Value = serde_json::from_str(&counted("1").unwrap()).unwrap();
    assert_eq!(
        (&shown["review_count"], &shown["review_type_count"]),
        (&json!("1"), &json!("2"))
    );
    assert!(counted("-1").is_err());
    let mut new = old.clone();
    new["review"] = json!({"round_title":"Card fronts","candidates":3,"frame_rate":8.0,"later_field":1,"suggestion":{
        "disposition":"needs_look","note":"<b>Hands</b>","source":"agent","later_field":true}});
    new["originals"][0]["candidate"] = json!(2);
    new["originals"][0]["take"] = json!(true);
    new["originals"][0]["reference"] = json!({"place":3,"label":"Earlier take"});
    let row = &decoded(&new)["rows"][0];
    assert_eq!(row["review"]["frame_rate"], 8.0);
    assert_eq!(row["review"]["round_title"], "Card fronts");
    assert_eq!(row["review"]["candidates"], 3);
    assert_eq!(row["review"]["suggestion"]["note"], "<b>Hands</b>");
    assert_eq!(row["originals"][0]["candidate"], 2);
    assert_eq!(row["originals"][0]["take"], true);
    assert_eq!(row["originals"][0]["reference"]["label"], "Earlier take");
    for (path, wrong) in [
        ("/review/frame_rate", json!(0.5)),
        ("/review/round_title", json!("t".repeat(513))),
        ("/review/candidates", json!(9)),
        ("/review/suggestion/disposition", json!("excluded")),
        ("/review/suggestion/source", json!("owner")),
        ("/review/suggestion/note", json!("n".repeat(4001))),
        ("/originals/0/candidate", json!(9)),
        ("/originals/0/take", json!("yes")),
        ("/originals/0/reference/place", json!(0)),
    ] {
        let mut bad = new.clone();
        *bad.pointer_mut(path).unwrap() = wrong;
        assert!(decode_needs_you(&page(&bad), &scope).is_err(), "{path}");
    }
    new["kind"] = json!("request");
    assert!(decode_needs_you(&page(&new), &scope).is_err());
}

#[test]
fn stored_allowed_projects_authorizes_and_clears_deterministically() {
    use crate::protocol::{clear_stored_projects, set_stored_projects};
    let stored = r#"{"use_stored_projects":true}"#;
    let change = |id: &str| json!({"project_id": id, "projection": "tickets"}).to_string();
    clear_stored_projects();
    assert!(decode_change(&change("p1"), stored).is_err());
    set_stored_projects(r#"["p1","p2"]"#).unwrap();
    assert!(decode_change(&change("p1"), stored).is_ok());
    assert!(decode_change(&change("p2"), stored).is_ok());
    assert!(decode_change(&change("p3"), stored).is_err());
    // Combining use_stored_projects with explicit allowed_projects is refused.
    assert!(
        decode_change(
            &change("p1"),
            r#"{"use_stored_projects":true,"allowed_projects":["p1"]}"#
        )
        .is_err()
    );
    assert!(set_stored_projects(r#"["dup","dup"]"#).is_err());
    clear_stored_projects();
    assert!(decode_change(&change("p1"), stored).is_err());
}
