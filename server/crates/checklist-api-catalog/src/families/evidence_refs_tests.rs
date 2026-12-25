//! Every published review `evidence_refs` item schema accepts exactly the
//! reference forms the server accepts: `{artifact_id, sha256}`,
//! `{source_capture_id, sha256}` and the exclusive `{decision_sha256}`.
//! `findings[]` and `finding_resolutions[]` also accept a bare artifact ID and
//! `{artifact_id}` without sha256 for an artifact of the reviewed submission.
use super::find_tool;
use serde_json::{Value, json};

const CONTRACT: &str = include_str!("../../../../../contracts/review-assessment.schema.json");
const HEX64: [&str; 2] = ["^[a-f0-9]{64}$", "^[0-9a-f]{64}$"];
const ID: &str = "0b7e3c1e-6a8f-4d55-9a57-6f1f3d2c9e41";

fn accepted() -> [Value; 3] {
    let sha = "a".repeat(64);
    [
        json!({"artifact_id":ID,"sha256":sha}),
        json!({"source_capture_id":ID,"sha256":sha}),
        json!({"decision_sha256":sha}),
    ]
}

/// Forms the server accepts only in `findings[]` and `finding_resolutions[]`.
fn submission_ids() -> [Value; 2] {
    [json!(ID), json!({"artifact_id":ID})]
}

fn refused() -> [Value; 5] {
    let sha = "a".repeat(64);
    [
        json!({"decision_sha256":sha,"artifact_id":ID,"sha256":sha}),
        json!({"decision_sha256":sha,"source_capture_id":ID,"sha256":sha}),
        json!({"source_capture_id":ID,"artifact_id":ID,"sha256":sha}),
        json!({"sha256":sha}),
        json!(""),
    ]
}

/// Validates the JSON Schema subset these item schemas use. An unknown keyword
/// fails the test, so a later schema change cannot pass unchecked.
fn valid(schema: &Value, value: &Value) -> bool {
    let rules = schema.as_object().expect("a schema object");
    rules.iter().all(|(keyword, rule)| match keyword.as_str() {
        "oneOf" => {
            rule.as_array()
                .unwrap()
                .iter()
                .filter(|s| valid(s, value))
                .count()
                == 1
        }
        "type" => type_matches(rule, value),
        "properties" => properties_valid(rule, value),
        "required" => rule
            .as_array()
            .unwrap()
            .iter()
            .all(|key| value.get(key.as_str().unwrap()).is_some()),
        "additionalProperties" => rule == &json!(true) || extra_absent(schema, value),
        "pattern" => string_matches(rule, value),
        "maxLength" => value
            .as_str()
            .is_none_or(|text| text.chars().count() as u64 <= rule.as_u64().unwrap()),
        "minLength" => value
            .as_str()
            .is_none_or(|text| text.chars().count() as u64 >= rule.as_u64().unwrap()),
        "description" | "format" => true,
        other => panic!("the test validator does not support {other}"),
    })
}

fn type_matches(rule: &Value, value: &Value) -> bool {
    match rule.as_str() {
        Some("object") => value.is_object(),
        Some("string") => value.is_string(),
        other => panic!("the test validator does not support type {other:?}"),
    }
}

fn properties_valid(rule: &Value, value: &Value) -> bool {
    let Some(fields) = value.as_object() else {
        return true;
    };
    fields
        .iter()
        .all(|(key, field)| rule.get(key).is_none_or(|schema| valid(schema, field)))
}

fn extra_absent(schema: &Value, value: &Value) -> bool {
    value.as_object().is_none_or(|fields| {
        fields
            .keys()
            .all(|key| schema["properties"].get(key).is_some())
    })
}

fn string_matches(rule: &Value, value: &Value) -> bool {
    let pattern = rule.as_str().unwrap();
    assert!(
        HEX64.contains(&pattern),
        "the test validator does not support pattern {pattern}"
    );
    value.as_str().is_none_or(|text| {
        text.len() == 64 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    })
}

fn assert_exact_forms(location: &str, item: &Value, finding: bool) {
    for form in accepted() {
        assert!(valid(item, &form), "{location} must accept {form}");
    }
    for form in submission_ids() {
        let accepts = valid(item, &form);
        assert_eq!(
            accepts, finding,
            "{location} with {form}: accepted={accepts}"
        );
    }
    for form in refused() {
        assert!(!valid(item, &form), "{location} must refuse {form}");
    }
}

/// Each location with whether it is a finding list.
fn review_locations(schema: &Value) -> Vec<(String, &Value, bool)> {
    let fields = &schema["properties"];
    let assessment = &fields["review_assessment"]["properties"];
    let mut rows = vec![(
        String::from("review_assessment"),
        &assessment["evidence_refs"],
        false,
    )];
    for section in [
        "acceptance",
        "project_requirements",
        "additional_requirements",
    ] {
        rows.push((
            format!("review_assessment.{section}[]"),
            &assessment[section]["items"]["properties"]["evidence_refs"],
            false,
        ));
    }
    for list in ["checks", "findings", "finding_resolutions"] {
        rows.push((
            format!("{list}[]"),
            &fields[list]["items"]["properties"]["evidence_refs"],
            list != "checks",
        ));
    }
    rows
}

#[test]
fn every_review_evidence_ref_schema_accepts_exactly_the_server_forms() {
    for method in ["review_record", "review_draft_save"] {
        let definition = find_tool(method).unwrap().definition();
        for (location, refs, finding) in review_locations(&definition["inputSchema"]) {
            assert_eq!(refs["type"], "array", "{method} {location}");
            assert_exact_forms(&format!("{method} {location}"), &refs["items"], finding);
        }
    }
    let context = find_tool("review_context").unwrap().definition();
    assert_exact_forms(
        "review_context",
        &context["inputSchema"]["properties"]["evidence_refs"]["items"],
        false,
    );
}

#[test]
fn review_assessment_contract_accepts_exactly_the_server_forms() {
    let contract: Value = serde_json::from_str(CONTRACT).unwrap();
    let item = &contract["$defs"]["evidenceRef"];
    assert_exact_forms("contracts evidenceRef", item, false);
    let reference = json!({"$ref":"#/$defs/evidenceRef"});
    assert_eq!(contract["properties"]["evidence_refs"]["items"], reference);
    for definition in ["requirementAssessment", "additionalRequirement"] {
        assert_eq!(
            contract["$defs"][definition]["properties"]["evidence_refs"]["items"],
            reference
        );
    }
}
