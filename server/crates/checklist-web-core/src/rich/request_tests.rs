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
        let mut data = pages[key].clone();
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
}
