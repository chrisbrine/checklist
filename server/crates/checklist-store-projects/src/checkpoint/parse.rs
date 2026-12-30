//! Field-level validation and parsing for structured `work_checkpoint` inputs (CL-644).

use super::{
    ISSUE_SEVERITIES, MAX_ISSUES, MAX_NEXT_STEP, MAX_PATHS, MAX_REFS, MAX_STEP_LEN, MAX_STEPS,
    MAX_WAITS, ROLES, WAIT_KINDS, clean_str, clean_text, decode_object, invalid,
};
use crate::Fault;
use checklist_domain::identity::identifier_valid;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IssueInput {
    summary: Option<String>,
    severity: Option<String>,
    kind: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitInput {
    kind: Option<String>,
    label: Option<String>,
    reference_id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EvidenceRefInput {
    kind: Option<String>,
    id: Option<String>,
    name: Option<String>,
    sha256: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HandoffInput {
    summary: Option<String>,
    context_notes: Option<String>,
    touched_paths: Option<Vec<String>>,
}

fn req_str(
    val: Option<String>,
    (field, max): (&str, usize),
    tok: Option<&str>,
) -> Result<String, Fault> {
    let raw = val.ok_or_else(|| invalid(field, "non-empty string"))?;
    clean_str(&raw, field, max, tok)
}

fn opt_str(
    val: Option<String>,
    (field, max): (&str, usize),
    tok: Option<&str>,
) -> Result<Option<String>, Fault> {
    val.map(|s| clean_str(&s, field, max, tok)).transpose()
}

fn opt_id(val: Option<String>, field: &str, msg: &str) -> Result<Option<String>, Fault> {
    val.map(|s| {
        identifier_valid(&s)
            .then_some(s)
            .ok_or_else(|| invalid(field, msg))
    })
    .transpose()
}

fn put_str(target: &mut Value, key: &str, val: Option<String>) {
    if let Some(s) = val {
        target[key] = Value::String(s);
    }
}

pub(super) fn parse_role(value: Option<&Value>, phase: &str) -> Result<String, Fault> {
    let Some(raw) = value.filter(|v| !v.is_null()) else {
        return Ok(if phase == "review" {
            "reviewer"
        } else {
            "implementer"
        }
        .to_owned());
    };
    raw.as_str()
        .filter(|s| ROLES.contains(s))
        .map(str::to_owned)
        .ok_or_else(|| {
            invalid(
                "next_responsible_role",
                "implementer|reviewer|coordinator|owner",
            )
        })
}

fn bounded_array<'a>(
    value: Option<&'a Value>,
    (field, max, expected): (&str, usize, &str),
) -> Result<Option<&'a [Value]>, Fault> {
    let Some(raw) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    raw.as_array()
        .filter(|a| a.len() <= max)
        .map(|a| Some(a.as_slice()))
        .ok_or_else(|| invalid(field, expected))
}

fn parse_items(
    value: Option<&Value>,
    spec: (&str, usize, &str),
    mut parse: impl FnMut(&Value) -> Result<Value, Fault>,
) -> Result<Value, Fault> {
    let Some(arr) = bounded_array(value, spec)? else {
        return Ok(json!([]));
    };
    Ok(Value::Array(
        arr.iter().map(&mut parse).collect::<Result<Vec<_>, _>>()?,
    ))
}

pub(super) fn parse_steps(value: Option<&Value>, token: Option<&str>) -> Result<Value, Fault> {
    parse_items(
        value,
        (
            "remaining_steps",
            MAX_STEPS,
            "array of at most 50 non-empty strings",
        ),
        |v| clean_text(Some(v), "remaining_steps", MAX_STEP_LEN, token).map(Value::String),
    )
}

pub(super) fn parse_issues(value: Option<&Value>, token: Option<&str>) -> Result<Value, Fault> {
    parse_items(
        value,
        (
            "open_issues",
            MAX_ISSUES,
            "array of at most 50 issue objects",
        ),
        |item| {
            let input: IssueInput = decode_object(item, "open_issues")?;
            let summary = req_str(input.summary, ("open_issues", MAX_STEP_LEN), token)?;
            let severity = match input.severity.as_deref() {
                None => "non_blocking",
                Some(s) if ISSUE_SEVERITIES.contains(&s) => s,
                Some(_) => {
                    return Err(invalid(
                        "open_issues",
                        "severity must be blocking or non_blocking",
                    ));
                }
            };
            let mut entry = json!({"summary": summary, "severity": severity});
            put_str(
                &mut entry,
                "kind",
                opt_str(input.kind, ("open_issues", 64), token)?,
            );
            Ok(entry)
        },
    )
}

pub(super) fn parse_waits(
    value: Option<&Value>,
    explicit_wait: Option<String>,
    token: Option<&str>,
) -> Result<(Option<String>, Value), Fault> {
    let mut out = Vec::new();
    let mut first_resource: Option<String> = None;
    if let Some(arr) = bounded_array(
        value,
        ("waits", MAX_WAITS, "array of at most 20 wait objects"),
    )? {
        for item in arr {
            let (label, entry) = parse_wait_item(item, token)?;
            first_resource = first_resource.or(label);
            out.push(entry);
        }
    }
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

pub(super) fn parse_evidence_refs(
    value: Option<&Value>,
    token: Option<&str>,
) -> Result<Value, Fault> {
    parse_items(
        value,
        (
            "evidence_refs",
            MAX_REFS,
            "array of at most 50 reference objects",
        ),
        |item| parse_evidence_ref_item(item, token),
    )
}

fn parse_wait_item(item: &Value, token: Option<&str>) -> Result<(Option<String>, Value), Fault> {
    let input: WaitInput = decode_object(item, "waits")?;
    let kind = input
        .kind
        .as_deref()
        .filter(|k| WAIT_KINDS.contains(k))
        .ok_or_else(|| {
            invalid(
                "waits",
                "kind must be resource|human_request|review|external",
            )
        })?;
    let label = req_str(input.label, ("waits", 200), token)?;
    let resource_label = (kind == "resource").then(|| label.clone());
    let mut entry = json!({"kind": kind, "label": label});
    put_str(
        &mut entry,
        "reference_id",
        opt_id(
            input.reference_id,
            "waits",
            "reference_id must be a valid identifier",
        )?,
    );
    Ok((resource_label, entry))
}

fn parse_evidence_ref_item(item: &Value, token: Option<&str>) -> Result<Value, Fault> {
    let input: EvidenceRefInput = decode_object(item, "evidence_refs")?;
    let mut entry = json!({"kind": req_str(input.kind, ("evidence_refs", 64), token)?});
    put_str(
        &mut entry,
        "id",
        opt_id(input.id, "evidence_refs", "id must be a valid identifier")?,
    );
    put_str(
        &mut entry,
        "name",
        opt_str(input.name, ("evidence_refs", 256), token)?,
    );
    if let Some(sha) = input.sha256 {
        if sha.len() != 64 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(invalid("evidence_refs", "sha256 must be 64 hex characters"));
        }
        entry["sha256"] = Value::String(sha.to_ascii_lowercase());
    }
    Ok(entry)
}

pub(super) fn parse_handoff(value: Option<&Value>, token: Option<&str>) -> Result<Value, Fault> {
    let Some(raw) = value.filter(|v| !v.is_null()) else {
        return Ok(Value::Null);
    };
    let input: HandoffInput = decode_object(raw, "handoff")?;
    let mut out = json!({});
    put_str(
        &mut out,
        "summary",
        opt_str(input.summary, ("handoff", MAX_NEXT_STEP), token)?,
    );
    put_str(
        &mut out,
        "context_notes",
        opt_str(input.context_notes, ("handoff", 8_000), token)?,
    );
    if let Some(arr) = input.touched_paths {
        if arr.len() > MAX_PATHS {
            return Err(invalid(
                "handoff",
                "touched_paths must be at most 100 strings",
            ));
        }
        let paths = arr
            .iter()
            .map(|p| clean_str(p, "handoff", 512, token).map(Value::String))
            .collect::<Result<Vec<_>, _>>()?;
        out["touched_paths"] = Value::Array(paths);
    }
    Ok(out)
}
