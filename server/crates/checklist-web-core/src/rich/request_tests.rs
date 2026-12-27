use super::*;
use serde_json::{Value, json};

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../../apps/macos/Tests/Shared/request-cases.json"
    ))
    .unwrap()
}

#[test]
fn shared_rules() {
    for case in fixture()["cases"].as_array().unwrap() {
        let d = &case["detail"];
        let body = json!({"data":{"schema_version":1,"item":d}});
        decode_request_detail(&body.to_string(), r#"{"project_id":"p","parent_id":"r"}"#).unwrap();
        let output = request_state(&d.to_string(), &case["draft"].to_string()).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&output).unwrap(),
            case["expected"],
            "{}",
            case["name"]
        );
    }
}

#[test]
fn every_page_checks_ancestry_and_selector() {
    let pages = &fixture()["examples"];
    for (key, decode, mut scope) in [
        (
            "answers",
            decode_request_answers as fn(&str, &str) -> Decoded,
            json!({}),
        ),
        (
            "recipients",
            decode_request_recipients,
            json!({"answer_id":"a"}),
        ),
        ("files", decode_request_files, json!({"kind":"submitted"})),
    ] {
        scope["project_id"] = json!("p");
        scope["parent_id"] = json!("r");
        check_pages(key, decode, scope, pages[key].clone());
    }
}

fn check_pages(key: &str, decode: fn(&str, &str) -> Decoded, scope: Value, mut data: Value) {
    for more in [false, true] {
        data["has_more"] = json!(more);
        data["next_cursor"] = json!(more.then_some("abc"));
        let body = json!({"data":data}).to_string();
        decode(&body, &scope.to_string()).unwrap();
        for k in scope.as_object().unwrap().keys() {
            let mut other = scope.clone();
            other[k] = json!("different");
            assert!(decode(&body, &other.to_string()).is_err());
        }
        let mut wrong = data.clone();
        match key {
            "answers" => wrong["forms"] = json!([]),
            "recipients" => wrong["request_id"] = json!("wrong"),
            _ => wrong["rows"][0]["version"] = json!("01"),
        }
        assert!(decode(&json!({"data":wrong}).to_string(), &scope.to_string()).is_err());
    }
}

#[test]
fn legacy_wire_bytes_do_not_grow() {
    // Older Mac media pages reject even a new null field.
    let mut row = json!({"id":"take","project_id":"p","task_id":null,"revision":"1",
        "form_revision":"1","kind":"media","target_id":"target","round_id":"round",
        "title":"Fishing idle","status":"open","blocking":false,"created_at":"2026-12-01T00:00:00Z"});
    let media = json!({"schema_version":1,"project_id":null,"rows":[row],"open_count":"1",
        "snoozed_count":"0","answered_count":"0","review_count":"1","review_type_count":"1",
        "has_more":false,"next_cursor":null});
    let typed: NeedsYou = serde_json::from_value(media.clone()).unwrap();
    assert_eq!(
        serde_json::to_vec(&json!(typed)).unwrap(),
        serde_json::to_vec(&media).unwrap()
    );

    row["kind"] = json!("request");
    row["target_id"] = Value::Null;
    row["round_id"] = Value::Null;
    let detail = json!({"summary":row,"description":"Choose","target":null,
        "fields":[{"id":"q","label":"Colour","kind":"text","required":true,
            "allow_custom":false,"multiple":false,"options":[]}],
        "answers":[{"id":"a","origin":"owner_verified","form_revision":"1","created_at":"now",
            "values":[{"field_id":"q","text":"red","files":[],"choice_ids":[]}]}]});
    let typed: RequestDetail = serde_json::from_value(detail.clone()).unwrap();
    assert_eq!(
        serde_json::to_vec(&json!(typed)).unwrap(),
        serde_json::to_vec(&detail).unwrap()
    );
}

#[test]
fn delivery_states_in_detail_and_both_pages() {
    let fixture = fixture();
    let cases = &fixture["examples"];
    let mut detail = fixture["cases"][0]["detail"].clone();
    let mut answers = cases["answers"].clone();
    let mut recipients = cases["recipients"].clone();
    let scope = r#"{"project_id":"p","parent_id":"r"}"#;
    let selected = r#"{"project_id":"p","parent_id":"r","answer_id":"a"}"#;
    detail["forms"] = answers["forms"].clone();
    detail["answer_total"] = json!("1");
    for state in [
        "queued",
        "acknowledged",
        "addressed",
        "delivered",
        "failed",
        "unknown",
        "saved_for_pickup",
        "fenced",
        "quarantined",
        "bogus",
    ] {
        recipients["rows"][0]["state"] = json!(state);
        answers["rows"][0]["recipients"] = recipients["rows"].clone();
        detail["answers"] = answers["rows"].clone();
        let request = json!({"data":{"schema_version":1,"item":detail}});
        let replies = [
            decode_request_detail(&request.to_string(), scope),
            decode_request_answers(&json!({"data":answers}).to_string(), scope),
            decode_request_recipients(&json!({"data":recipients}).to_string(), selected),
        ];
        assert_eq!(replies.map(|r| r.is_ok()), [state != "bogus"; 3], "{state}");
    }
}

#[test]
fn file_needed_for_complete_answer_only() {
    let f = fixture();
    let part = f["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "part")
        .unwrap();
    let state = request_state(&part["detail"].to_string(), &part["draft"].to_string()).unwrap();
    let actions = &serde_json::from_str::<Value>(&state).unwrap()["actions"];
    assert_eq!(actions["answer"], "file");
    for allowed in ["snooze", "cancel", "partial"] {
        assert_eq!(actions.get(allowed), Some(&Value::Null));
    }
}

#[test]
fn file_state_guards_json_null_and_matches_question_kind() {
    let f = fixture();
    let reference = f["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == "reference")
        .unwrap();
    let mut detail = reference["detail"].clone();

    // JSON null object_id on a local reference must not trigger mixed-mode invalidation.
    let mut null_copy = reference["draft"].clone();
    null_copy["files"]["f"][0]["object_id"] = Value::Null;
    let out: Value =
        serde_json::from_str(&request_state(&detail.to_string(), &null_copy.to_string()).unwrap())
            .unwrap();
    assert_eq!(out["actions"]["answer"], Value::Null);

    // Mismatched item kind on "file", "either", and "directory" questions must be invalid.
    for (q_kind, item) in [
        ("file", json!({"attachment_id": "a", "kind": "directory"})),
        ("either", json!({"attachment_id": "a", "kind": "directory"})),
        ("either", json!({"object_id": "o", "kind": "directory"})),
        ("directory", json!({"attachment_id": "a", "kind": "file"})),
        ("file", json!({"attachment_id": "a", "kind": 7})),
    ] {
        detail["fields"][0]["kind"] = json!(q_kind);
        let draft = json!({"files": {"f": [item]}});
        let out: Value =
            serde_json::from_str(&request_state(&detail.to_string(), &draft.to_string()).unwrap())
                .unwrap();
        assert_eq!(out["actions"]["answer"], "invalid", "{q_kind} {item}");
    }

    // Regular file local reference on "either" question is valid (matches server contract).
    detail["fields"][0]["kind"] = json!("either");
    let valid_either = json!({"files": {"f": [{"attachment_id": "a", "kind": "file"}]}});
    let out: Value = serde_json::from_str(
        &request_state(&detail.to_string(), &valid_either.to_string()).unwrap(),
    )
    .unwrap();
    assert_eq!(out["actions"]["answer"], Value::Null);
}
