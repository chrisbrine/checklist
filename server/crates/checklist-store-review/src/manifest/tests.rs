use super::*;
use serde_json::json;

const SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn details<T>(result: Checked<T>) -> Value {
    result.err().expect("expected a refusal").details()
}

#[test]
fn missing_manifest_names_the_object() {
    assert_eq!(
        details(object(&json!({"project_id":"p"}))),
        json!({"field":"evidence_manifest","expected":"object"})
    );
    assert!(object(&json!({"evidence_manifest":{"kind":"artifact"}})).is_ok());
}

#[test]
fn artifact_refs_name_the_entry_key() {
    let field = "evidence_manifest.artifact_refs";
    let refused = details(artifact_refs(
        field,
        &[json!({"attachment_id":"a1","sha256":SHA})],
    ));
    assert_eq!(
        refused["field"],
        "evidence_manifest.artifact_refs[0].artifact_id"
    );
    assert!(
        refused["expected"]
            .as_str()
            .unwrap()
            .contains("not attachment_id")
    );
    let rows = [
        json!({"artifact_id":"a1","sha256":SHA}),
        json!({"artifact_id":"a2","sha256":"ABC"}),
    ];
    assert_eq!(
        details(artifact_refs(field, &rows))["field"],
        "evidence_manifest.artifact_refs[1].sha256"
    );
    assert_eq!(
        details(artifact_refs(field, &[json!("a1")])),
        json!({"field":"evidence_manifest.artifact_refs[0]","expected":"object with artifact_id and sha256"})
    );
    assert!(artifact_refs(field, &rows[..1]).is_ok());
}

#[test]
fn lists_and_strings_name_the_path() {
    assert_eq!(
        details(array_at(
            &json!({"checks":{}}),
            "checks",
            "evidence_manifest.checks",
            100
        )),
        json!({"field":"evidence_manifest.checks","expected":"array of at most 100 entries"})
    );
    assert_eq!(
        details(text_at(
            &Value::Null,
            "evidence_manifest.installed_build_id",
            512
        )),
        json!({"field":"evidence_manifest.installed_build_id",
            "expected":"non-empty string of at most 512 bytes"})
    );
}

#[test]
fn measures_name_the_failed_value() {
    let row = json!({"name":"heap","unit":"MB","limit":1,"before":2,"after":3});
    assert!(measures(&json!({"measures":[row.clone()]}), "evidence_manifest.measures").is_ok());
    let mut split = row.clone();
    split["unit"] = "M\nB".into();
    assert_eq!(
        details(measures(&json!({"measures":[row.clone(), split]}), "evidence_manifest.measures")),
        json!({"field":"evidence_manifest.measures[1].unit","expected":"single-line string"})
    );
    let mut text = row.clone();
    text["after"] = "3".into();
    assert_eq!(
        details(measures(&json!({"measures":[text]}), "evidence_manifest.measures"))["field"],
        "evidence_manifest.measures[0].after"
    );
    assert_eq!(
        details(measures(&json!({"measures":[row.clone(), row]}), "evidence_manifest.measures"))["field"],
        "evidence_manifest.measures"
    );
}

#[test]
fn playtest_bundle_names_the_missing_part() {
    let file = |id: &str| json!({"artifact_id":id,"sha256":SHA});
    let mut bundle = json!({"build":{"artifact_id":"b","sha256":SHA,"build_id":"1","version":"1",
        "platform":"mac"},"scenario":file("c"),"log":file("l"),"state_files":[file("s")],
        "screenshots":[file("p")]});
    assert_eq!(playtest_files(&bundle).unwrap().len(), 5);
    bundle["scenario"] = json!("Open the map.");
    assert_eq!(
        details(playtest_files(&bundle))["field"],
        "evidence_manifest.playtest_bundle.scenario"
    );
    bundle["scenario"] = file("c");
    bundle["screenshots"] = json!([]);
    assert_eq!(
        details(playtest_files(&bundle)),
        json!({"field":"evidence_manifest.playtest_bundle.screenshots","expected":"non-empty array"})
    );
    bundle["screenshots"] = json!([file("s")]);
    assert_eq!(
        details(playtest_files(&bundle))["field"],
        "evidence_manifest.playtest_bundle"
    );
    bundle["log"] = json!({"attachment_id":"l","sha256":SHA});
    assert_eq!(
        details(playtest_files(&bundle))["field"],
        "evidence_manifest.playtest_bundle.log.artifact_id"
    );
}

#[test]
fn kind_names_the_conflicting_field() {
    assert_eq!(kind(&json!({})).unwrap(), "artifact");
    assert_eq!(
        kind(&json!({"source_capture":{"capture_id":"c"}})).unwrap(),
        "source"
    );
    assert_eq!(
        details(kind(&json!({"kind":"artifact","source_capture":{}}))),
        json!({"field":"evidence_manifest.source_capture","expected":"absent for kind artifact"})
    );
    assert_eq!(
        details(kind(&json!({"kind":"decision","decision":{}})))["field"],
        "evidence_manifest.decision.text"
    );
    assert_eq!(
        details(kind(&json!({"kind":"proof"})))["field"],
        "evidence_manifest.kind"
    );
}
