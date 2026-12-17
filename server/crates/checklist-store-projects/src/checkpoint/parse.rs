//! Field-level validation and parsing for structured `work_checkpoint` inputs (CL-644).

use super::{
    ISSUE_SEVERITIES, MAX_ISSUES, MAX_NEXT_STEP, MAX_PATHS, MAX_REFS, MAX_STEP_LEN, MAX_STEPS,
    MAX_WAITS, ROLES, WAIT_KINDS, check_object, clean_text, invalid, parse_optional_text,
};
use crate::Fault;
use checklist_domain::identity::identifier_valid;
use serde_json::{Map, Value, json};

pub(super) fn parse_role(value: Option<&Value>, phase: &str) -> Result<String, Fault> {
    let default = if phase == "review" {
        "reviewer"
    } else {
        "implementer"
    };
    let Some(raw) = value.filter(|v| !v.is_null()) else {
        return Ok(default.to_owned());
    };
    let role = raw.as_str().filter(|s| ROLES.contains(s)).ok_or_else(|| {
        invalid(
            "next_responsible_role",
            "implementer|reviewer|coordinator|owner",
        )
    })?;
    Ok(role.to_owned())
}

fn parse_bounded_array<'a>(
    value: Option<&'a Value>,
    field: &str,
    max: usize,
    expected: &str,
) -> Result<Option<&'a [Value]>, Fault> {
    let Some(raw) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let arr = raw
        .as_array()
        .filter(|a| a.len() <= max)
        .ok_or_else(|| invalid(field, expected))?;
    Ok(Some(arr.as_slice()))
}

pub(super) fn parse_steps(value: Option<&Value>, token: Option<&str>) -> Result<Value, Fault> {
    let Some(arr) = parse_bounded_array(
        value,
        "remaining_steps",
        MAX_STEPS,
        "array of at most 50 non-empty strings",
    )?
    else {
        return Ok(json!([]));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(Value::String(clean_text(
            Some(item),
            "remaining_steps",
            MAX_STEP_LEN,
            token,
        )?));
    }
    Ok(Value::Array(out))
}

pub(super) fn parse_issues(value: Option<&Value>, token: Option<&str>) -> Result<Value, Fault> {
    let Some(arr) = parse_bounded_array(
        value,
        "open_issues",
        MAX_ISSUES,
        "array of at most 50 issue objects",
    )?
    else {
        return Ok(json!([]));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(parse_issue_item(item, token)?);
    }
    Ok(Value::Array(out))
}

fn parse_issue_item(item: &Value, token: Option<&str>) -> Result<Value, Fault> {
    let obj = check_object(item, "open_issues", &["summary", "severity", "kind"])?;
    let summary = clean_text(obj.get("summary"), "open_issues", MAX_STEP_LEN, token)?;
    let severity = match obj.get("severity").filter(|v| !v.is_null()) {
        None => "non_blocking",
        Some(v) => v
            .as_str()
            .filter(|s| ISSUE_SEVERITIES.contains(s))
            .ok_or_else(|| invalid("open_issues", "severity must be blocking or non_blocking"))?,
    };
    let mut entry = json!({"summary": summary, "severity": severity});
    if let Some(kind) = parse_optional_text(obj.get("kind"), "open_issues", 64, token)? {
        entry["kind"] = Value::String(kind);
    }
    Ok(entry)
}

pub(super) fn parse_waits(
    value: Option<&Value>,
    explicit_wait: Option<String>,
    token: Option<&str>,
) -> Result<(Option<String>, Value), Fault> {
    let (mut out, first_resource) = parse_wait_list(value, token)?;
    let waiting = explicit_wait.or(first_resource);
    if let Some(ref res) = waiting
        && !out
            .iter()
            .any(|w| w["kind"] == "resource" && w["label"].as_str() == Some(res.as_str()))
    {
        out.insert(0, json!({"kind": "resource", "label": res}));
    }
    Ok((waiting, Value::Array(out)))
}

fn parse_wait_list(
    value: Option<&Value>,
    token: Option<&str>,
) -> Result<(Vec<Value>, Option<String>), Fault> {
    let Some(arr) = parse_bounded_array(value, "waits", MAX_WAITS, "array of at most 20 wait objects")?
    else {
        return Ok((Vec::new(), None));
    };
    let mut out = Vec::with_capacity(arr.len());
    let mut first_resource: Option<String> = None;
    for item in arr {
        let (entry, res) = parse_wait_item(item, token)?;
        first_resource = first_resource.or(res);
        out.push(entry);
    }
    Ok((out, first_resource))
}

fn parse_wait_item(item: &Value, token: Option<&str>) -> Result<(Value, Option<String>), Fault> {
    let obj = check_object(item, "waits", &["kind", "label", "reference_id"])?;
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .filter(|k| WAIT_KINDS.contains(k))
        .ok_or_else(|| invalid("waits", "kind must be resource|human_request|review|external"))?;
    let label = clean_text(obj.get("label"), "waits", 200, token)?;
    let resource = (kind == "resource").then(|| label.clone());
    let mut entry = json!({"kind": kind, "label": label});
    if let Some(reference_id) = obj.get("reference_id").filter(|v| !v.is_null()) {
        let id = reference_id
            .as_str()
            .filter(|s| identifier_valid(s))
            .ok_or_else(|| invalid("waits", "reference_id must be a valid identifier"))?;
        entry["reference_id"] = Value::String(id.to_owned());
    }
    Ok((entry, resource))
}

pub(super) fn parse_evidence_refs(
    value: Option<&Value>,
    token: Option<&str>,
) -> Result<Value, Fault> {
    let Some(arr) = parse_bounded_array(
        value,
        "evidence_refs",
        MAX_REFS,
        "array of at most 50 reference objects",
    )?
    else {
        return Ok(json!([]));
    };
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(parse_evidence_ref_item(item, token)?);
    }
    Ok(Value::Array(out))
}

fn parse_evidence_ref_item(item: &Value, token: Option<&str>) -> Result<Value, Fault> {
    let obj = check_object(item, "evidence_refs", &["kind", "id", "name", "sha256"])?;
    let kind = clean_text(obj.get("kind"), "evidence_refs", 64, token)?;
    let mut entry = json!({"kind": kind});
    if let Some(id_val) = obj.get("id").filter(|v| !v.is_null()) {
        let id = id_val
            .as_str()
            .filter(|s| identifier_valid(s))
            .ok_or_else(|| invalid("evidence_refs", "id must be a valid identifier"))?;
        entry["id"] = Value::String(id.to_owned());
    }
    if let Some(name) = parse_optional_text(obj.get("name"), "evidence_refs", 256, token)? {
        entry["name"] = Value::String(name);
    }
    if let Some(sha) = obj.get("sha256").filter(|v| !v.is_null()) {
        let hex = sha
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| invalid("evidence_refs", "sha256 must be 64 hex characters"))?;
        entry["sha256"] = Value::String(hex.to_ascii_lowercase());
    }
    Ok(entry)
}

pub(super) fn parse_handoff(value: Option<&Value>, token: Option<&str>) -> Result<Value, Fault> {
    let Some(raw) = value.filter(|v| !v.is_null()) else {
        return Ok(Value::Null);
    };
    let obj = check_object(raw, "handoff", &["summary", "context_notes", "touched_paths"])?;
    let mut out = Map::new();
    if let Some(summary) = parse_optional_text(obj.get("summary"), "handoff", MAX_NEXT_STEP, token)?
    {
        out.insert("summary".into(), Value::String(summary));
    }
    if let Some(notes) = parse_optional_text(obj.get("context_notes"), "handoff", 8_000, token)? {
        out.insert("context_notes".into(), Value::String(notes));
    }
    if let Some(arr) = parse_bounded_array(
        obj.get("touched_paths"),
        "handoff",
        MAX_PATHS,
        "touched_paths must be at most 100 strings",
    )? {
        let mut paths = Vec::with_capacity(arr.len());
        for p in arr {
            paths.push(Value::String(clean_text(Some(p), "handoff", 512, token)?));
        }
        out.insert("touched_paths".into(), Value::Array(paths));
    }
    Ok(Value::Object(out))
}
