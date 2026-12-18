//! Recursive nested JSON schema key validation for installed skill examples (CL-662).

use super::catalog::{Finding, FindingKind};
use serde_json::{Map, Value};

pub(crate) fn check_nested_top_properties(
    loc: (&str, usize, &str),
    obj: &Map<String, Value>,
    schema: &Value,
    findings: &mut Vec<Finding>,
) {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (key, val) in obj {
        if let Some(sub) = props.get(key) {
            check_nested_schema(loc, key, val, sub, findings);
        }
    }
}

fn check_nested_schema(
    loc: (&str, usize, &str),
    path: &str,
    value: &Value,
    schema: &Value,
    findings: &mut Vec<Finding>,
) {
    if let Some(map) = value.as_object() {
        check_nested_object(loc, path, map, schema, findings);
        return;
    }
    let (Some(items), Some(item_schema)) = (value.as_array(), schema.get("items")) else {
        return;
    };
    let elem_path = format!("{path}[]");
    for item in items {
        check_nested_schema(loc, &elem_path, item, item_schema, findings);
    }
}

fn check_nested_object(
    loc: (&str, usize, &str),
    path: &str,
    map: &Map<String, Value>,
    schema: &Value,
    findings: &mut Vec<Finding>,
) {
    let Some(props) = schema.get("properties").and_then(Value::as_object) else {
        if let Some(branch) = best_union_object_branch(map, schema) {
            check_nested_object(loc, path, map, branch, findings);
        }
        return;
    };
    let strict = schema.get("additionalProperties") == Some(&Value::Bool(false));
    for (key, val) in map {
        check_nested_field(loc, path, (key, val), (props, strict), findings);
    }
}

fn check_nested_field(
    loc: (&str, usize, &str),
    path: &str,
    (key, val): (&str, &Value),
    (props, strict): (&Map<String, Value>, bool),
    findings: &mut Vec<Finding>,
) {
    let field_path = format!("{path}.{key}");
    if let Some(sub) = props.get(key) {
        check_nested_schema(loc, &field_path, val, sub, findings);
        return;
    }
    if strict {
        findings.push(Finding::new(
            FindingKind::StaleArgument,
            loc.0,
            loc.2,
            format!(
                "line {}: nested argument `{field_path}` is not in live `{}` inputSchema",
                loc.1, loc.2
            ),
        ));
    }
}

fn best_union_object_branch<'a>(map: &Map<String, Value>, schema: &'a Value) -> Option<&'a Value> {
    let branches = schema
        .get("oneOf")
        .or_else(|| schema.get("anyOf"))
        .and_then(Value::as_array)?;
    branches
        .iter()
        .filter(|b| b.get("properties").and_then(Value::as_object).is_some())
        .max_by_key(|b| union_branch_score(map, b))
}

fn union_branch_score(map: &Map<String, Value>, branch: &Value) -> (usize, usize) {
    let props = branch["properties"].as_object().unwrap();
    let const_hits = map
        .iter()
        .filter(|(k, v)| {
            props
                .get(*k)
                .and_then(|s| {
                    s.get("const")
                        .or_else(|| s.get("enum").and_then(|e| e.get(0)))
                })
                .is_some_and(|expected| expected == *v)
        })
        .count();
    let key_hits = map.keys().filter(|k| props.contains_key(*k)).count();
    (const_hits, key_hits)
}
