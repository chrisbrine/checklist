//! Pass 34 `required_proof` and acceptance coverage evaluation helpers.
use super::{Entry, Invalid, array};
use checklist_domain::identity::Digest;
use checklist_store_projects::Fault;
use serde_json::{Value, json};

pub(super) enum ItemOutcome {
    Covered(Value),
    Uncovered(Value),
}

pub(super) fn evaluate_item(index: usize, item: &Value, row: Option<&Entry<'_>>, checks: &[Value]) -> Result<ItemOutcome, Invalid> {
    let parsed = checklist_domain::acceptance::parse_item(item, index)
        .map_err(|(field, expected)| Invalid::new(field, expected))?;
    let excerpt: String = parsed.text.chars().take(80).collect();
    if let Some(profile) = parsed.required_council && row.is_none_or(|r| r.refs.is_empty()) {
        return Ok(ItemOutcome::Uncovered(json!({"item":index+1,"item_index":index,"text":excerpt,
            "required_council":profile, "reason":"council requirement needs evidence, not a limitation alone"})));
    }
    if parsed.required_proof.is_empty() {
        return Ok(evaluate_plain_item(index, parsed.text, &excerpt, row));
    }
    let missing = missing_proofs(&parsed.required_proof, row, checks);
    if !missing.is_empty() {
        let reason = format!("required proof missing: {}", missing.join(", "));
        return Ok(uncovered_required(index, &excerpt, &parsed.required_proof, Some(&missing), &reason));
    }
    let Some(row) = row else {
        return Ok(uncovered_required(index, &excerpt, &parsed.required_proof, Some(&parsed.required_proof), "no evidence or limitation"));
    };
    if matches!(row.observation, Some("installed" | "native")) && !has_installed_or_carried_ref(row.refs) {
        return Ok(uncovered_required(index, &excerpt, &parsed.required_proof, None, "a check-runner report is required"));
    }
    Ok(ItemOutcome::Covered(json!({
        "item": index, "text": parsed.text, "evidence_refs": row.refs,
        "limitation": row.limitation, "observation": row.observation,
        "required_proof": parsed.required_proof, "coverage": "covered",
    })))
}

fn uncovered_required(index: usize, excerpt: &str, required_proof: &[&'static str], missing_proof: Option<&[&'static str]>, reason: &str) -> ItemOutcome {
    let mut row = json!({
        "item": index + 1, "item_index": index, "text": excerpt,
        "required_proof": required_proof, "reason": reason,
    });
    if let Some(missing) = missing_proof { row["missing_proof"] = json!(missing); }
    ItemOutcome::Uncovered(row)
}

fn evaluate_plain_item(index: usize, text: &str, excerpt: &str, row: Option<&Entry<'_>>) -> ItemOutcome {
    if let Some(reason) = row.map_or(Some("no evidence or limitation"), gap) {
        return ItemOutcome::Uncovered(json!({"item":index+1,"text":excerpt,"reason":reason}));
    }
    let Some(row) = row else {
        return ItemOutcome::Uncovered(json!({"item":index+1,"text":excerpt,"reason":"no evidence or limitation"}));
    };
    ItemOutcome::Covered(json!({
        "item": index, "text": text, "evidence_refs": row.refs,
        "limitation": row.limitation, "observation": row.observation, "coverage": "covered",
    }))
}

fn gap(row: &Entry<'_>) -> Option<&'static str> {
    if row.refs.is_empty() && row.limitation.is_none() && row.observation != Some("owner") {
        Some("no evidence or limitation")
    } else if matches!(row.observation, Some("installed" | "native")) && !row.refs.iter().any(|r| r["kind"] == "check_runner_report") {
        Some("a check-runner report is required")
    } else {
        None
    }
}

fn missing_proofs(required: &[&'static str], row: Option<&Entry<'_>>, checks: &[Value]) -> Vec<&'static str> {
    required.iter().copied().filter(|kind| row.is_none_or(|entry| !proof_satisfied(kind, entry, checks))).collect()
}

fn proof_satisfied(kind: &str, row: &Entry<'_>, checks: &[Value]) -> bool {
    match kind {
        "test" => row.refs.iter().any(|r| is_passing_test_ref(r, checks)),
        "installed" | "native" => has_installed_or_carried_ref(row.refs),
        "owner" => row.observation == Some("owner"),
        _ => false,
    }
}

fn is_passing_test_ref(reference: &Value, checks: &[Value]) -> bool {
    match reference["kind"].as_str() {
        Some("check") => reference["name"].as_str().is_some_and(|name| {
            checks.iter().any(|check| (check["name"] == name || check["label"] == name) && check["result"] == "passed")
        }),
        Some("carried" | "attachment" | "check_runner_report") => true,
        _ => false,
    }
}

fn has_installed_or_carried_ref(refs: &[Value]) -> bool {
    refs.iter().any(|r| matches!(r["kind"].as_str(), Some("check_runner_report" | "carried")))
}

/// Build `review_contract.acceptance` entries with optional `required_proof` pinned in the digest.
pub fn contract_acceptance(ticket: &Value) -> Result<Vec<Value>, Fault> {
    array(ticket, "acceptance", 1_000).map_err(Fault::code)?.iter().enumerate().map(|(i, v)| {
        let parsed = checklist_domain::acceptance::parse_item(v, i).map_err(|_| Fault::code("INVALID_INPUT"))?;
        let mut item = json!({
            "id": format!("acceptance:{i}"), "text": parsed.text,
            "kind": "acceptance", "sha256": Digest::hash(parsed.text.as_bytes()),
        });
        if !parsed.required_proof.is_empty() { item["required_proof"] = json!(parsed.required_proof); }
        if let Some(profile) = parsed.required_council { item["required_council"] = json!(profile); }
        Ok(item)
    }).collect()
}

/// Build uncovered entries for acceptance items declaring `"owner"` in `required_proof`
/// when ticket-scoped trusted owner channel proof is absent.
pub(crate) fn owner_proof_uncovered(map: &[Value]) -> Vec<Value> {
    map.iter().filter(|row| {
        row["required_proof"].as_array().is_some_and(|list| list.iter().any(|kind| kind == "owner"))
    }).map(|row| {
        let index = usize::try_from(row["item"].as_u64().unwrap_or(0)).unwrap_or(0);
        let excerpt: String = row["text"].as_str().unwrap_or_default().chars().take(80).collect();
        json!({
            "item": index + 1, "item_index": index, "text": excerpt,
            "required_proof": row["required_proof"], "missing_proof": ["owner"],
            "reason": "trusted owner decision on the owner channel is required",
        })
    }).collect()
}
