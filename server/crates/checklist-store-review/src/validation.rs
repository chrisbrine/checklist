//! Bounded JSON validation for the review command fragment.
mod required_proof;
pub use required_proof::contract_acceptance;
pub(crate) use required_proof::owner_proof_uncovered;

use checklist_domain::review::Verdict;
use required_proof::{ItemOutcome, evaluate_item};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub fn verdict(args: &Value) -> Result<Verdict, &'static str> {
    let blocked_on = args.get("blocked_on").map(|value| text(value, 40)).transpose()?;
    let verdict = Verdict::parse(text(&args["verdict"], 40)?, blocked_on)?;
    if matches!(verdict, Verdict::ImplementationBlocked | Verdict::EvidenceMissing | Verdict::NotRun) || args.get("reason").is_some() {
        text(&args["reason"], 8_000)?;
    }
    if verdict == Verdict::NotRun { text(&args["check"], 200)?; }
    else if args.get("check").is_some() { return Err("INVALID_INPUT"); }
    if matches!(verdict, Verdict::EvidenceMissing | Verdict::NotRun)
        && (!array(args, "findings", 100)?.is_empty() || !array(args, "finding_resolutions", 100)?.is_empty())
    {
        return Err("INVALID_INPUT");
    }
    Ok(verdict)
}

pub fn text(value: &Value, limit: usize) -> Result<&str, &'static str> {
    value.as_str().filter(|s| s.len() <= limit && !s.trim().is_empty()).map(str::trim).ok_or("INVALID_INPUT")
}

pub fn array<'a>(value: &'a Value, key: &str, limit: usize) -> Result<&'a [Value], &'static str> {
    match value.get(key) {
        None => Ok(&[]),
        Some(value) => value.as_array().filter(|items| items.len() <= limit).map(Vec::as_slice).ok_or("INVALID_INPUT"),
    }
}

pub fn exact_sha(value: &Value) -> Result<&str, &'static str> {
    let value = text(value, 64)?;
    if value.len() != 64 || !value.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) {
        return Err("INVALID_INPUT");
    }
    Ok(value)
}

pub fn distinct<'a>(rows: &'a [Value], key: &str) -> Result<BTreeSet<&'a str>, &'static str> {
    let keys: BTreeSet<&str> = rows.iter().map(|row| text(&row[key], 512)).collect::<Result<_, _>>()?;
    if keys.len() != rows.len() { return Err("INVALID_INPUT"); }
    Ok(keys)
}

/// An input refusal that names the field path and the expected form.
#[derive(Debug, PartialEq, Eq)]
pub struct Invalid {
    pub field: String,
    pub expected: String,
}

impl Invalid {
    pub fn new(field: impl Into<String>, expected: impl Into<String>) -> Self {
        Self { field: field.into(), expected: expected.into() }
    }
    pub fn details(&self) -> Value { json!({"field":self.field,"expected":self.expected}) }
}

pub fn text_at<'a>(value: &'a Value, field: &str, limit: usize) -> Result<&'a str, Invalid> {
    text(value, limit).map_err(|_| Invalid::new(field, format!("non-empty string of at most {limit} bytes")))
}

pub fn array_at<'a>(value: &'a Value, key: &str, field: &str, limit: usize) -> Result<&'a [Value], Invalid> {
    array(value, key, limit).map_err(|_| Invalid::new(field, format!("array of at most {limit} entries")))
}

pub fn sha_at<'a>(value: &'a Value, field: &str) -> Result<&'a str, Invalid> {
    exact_sha(value).map_err(|_| Invalid::new(field, "SHA-256 as 64 lowercase hex characters"))
}

/// One validated `acceptance_evidence` entry.
pub(super) struct Entry<'a> {
    pub(super) refs: &'a [Value],
    pub(super) limitation: Option<&'a str>,
    pub(super) observation: Option<&'a str>,
}

/// Normalize basic coverage before work or manifest writes. Scoped attachment
/// and reviewer provenance is checked by the store. Refusals name the input
/// path; `uncovered` keeps the recorded 1-based `item` numbering.
pub fn coverage(items: &[Value], input: &[Value], checks: &[Value]) -> Result<(Vec<Value>, Vec<Value>), Invalid> {
    let mut ordered: Vec<Option<Entry>> = items.iter().map(|_| None).collect();
    for (position, row) in input.iter().enumerate() {
        let field = format!("acceptance_evidence[{position}]");
        let index = row["item"].as_u64().and_then(|i| usize::try_from(i).ok()).filter(|i| *i < items.len())
            .ok_or_else(|| Invalid::new(format!("{field}.item"), format!("0-based acceptance item index below {}", items.len())))?;
        if ordered[index].replace(entry(row, &field, checks)?).is_some() {
            return Err(Invalid::new(format!("{field}.item"), "an item index that no other entry uses"));
        }
    }
    let (mut evidence, mut uncovered) = (Vec::with_capacity(items.len()), Vec::new());
    for (index, (item, row)) in items.iter().zip(&ordered).enumerate() {
        match evaluate_item(index, item, row.as_ref(), checks)? {
            ItemOutcome::Covered(row) => evidence.push(row),
            ItemOutcome::Uncovered(row) => uncovered.push(row),
        }
    }
    Ok((evidence, uncovered))
}

fn entry<'a>(row: &'a Value, field: &str, checks: &[Value]) -> Result<Entry<'a>, Invalid> {
    let refs = array_at(row, "evidence_refs", &format!("{field}.evidence_refs"), 100)?;
    let limitation = row.get("limitation").map(|v| text_at(v, &format!("{field}.limitation"), 8_000)).transpose()?;
    let observation = match row.get("observation").map(|v| text(v, 30)).transpose() {
        Ok(value @ (None | Some("owner" | "installed" | "native"))) => value,
        _ => return Err(Invalid::new(format!("{field}.observation"), "one of owner, installed, native")),
    };
    for (index, reference) in refs.iter().enumerate() {
        coverage_reference(reference, &format!("{field}.evidence_refs[{index}]"), checks)?;
    }
    Ok(Entry { refs, limitation, observation })
}

fn coverage_reference(entry: &Value, field: &str, checks: &[Value]) -> Result<(), Invalid> {
    let at = |key: &str| format!("{field}.{key}");
    match entry["kind"].as_str() {
        Some("check") => {
            let name = text_at(&entry["name"], &at("name"), 200)?;
            check_result(name, &at("name"), checks)?;
        }
        Some("carried") => {
            text_at(&entry["producer"], &at("producer"), 1_000)?;
            text_at(&entry["target"], &at("target"), 1_000)?;
            sha_at(&entry["sha256"], &at("sha256"))?;
        }
        Some("attachment" | "check_runner_report") => {
            text_at(&entry["attachment_id"], &at("attachment_id"), 512)?;
            sha_at(&entry["sha256"], &at("sha256"))?;
            if entry["kind"] == "check_runner_report" { text_at(&entry["build_id"], &at("build_id"), 512)?; }
        }
        _ => return Err(Invalid::new(at("kind"), "one of attachment, check, carried, check_runner_report")),
    }
    Ok(())
}

fn check_result(name: &str, field: &str, checks: &[Value]) -> Result<(), Invalid> {
    let mut first_match = None;
    for (index, check) in checks.iter().enumerate() {
        if check["name"] != name && check["label"] != name {
            continue;
        }
        if matches!(
            check["result"].as_str(),
            Some("passed" | "failed" | "not_run")
        ) {
            return Ok(());
        }
        first_match.get_or_insert(index);
    }
    let Some(index) = first_match else {
        return Err(Invalid::new(
            field,
            "name or label of an evidence_manifest.checks entry",
        ));
    };
    Err(Invalid::new(
        format!("evidence_manifest.checks[{index}].result"),
        "one of passed, failed or not_run. Put descriptive text in label",
    ))
}

#[cfg(test)]
mod tests;
