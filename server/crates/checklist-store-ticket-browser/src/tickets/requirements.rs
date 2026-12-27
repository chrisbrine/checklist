use checklist_domain::protocol::dto::ReviewRequirements;
use serde_json::{Value, json};

const DEFAULT_CHECK: &str =
    "Assess every applicable acceptance and project requirement on the exact target.";
const DEFAULT_REJECT_BAR: &str = "Reject a supported unmet requirement or actionable defect. \
    Report blocked when necessary evidence or access is unavailable.";

pub(crate) fn effective_required_gates(policy: &Value, kind: &str) -> Vec<String> {
    let override_gates = policy["task_kind_overrides"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|rule| rule["kind"] == kind)
        .and_then(|rule| rule.get("required_gates"));
    let chosen = override_gates
        .or_else(|| policy.get("required_gates"))
        .and_then(Value::as_array);
    match chosen {
        Some(items) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        None => vec!["review".to_owned()],
    }
}

pub(crate) fn resolve_review_requirements(
    policy: &Value,
    kind: &str,
    policy_revision: i64,
) -> ReviewRequirements {
    let config = &policy["review_requirements"];
    let fallback = json!({
        "checks": [{"id": "acceptance", "text": DEFAULT_CHECK}],
        "reject_bar": DEFAULT_REJECT_BAR,
        "required_evidence_types": [],
    });
    let selected = config["kind_overrides"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|row| row["kind"] == kind)
        .and_then(|row| row.get("requirement"))
        .or_else(|| config.get("default"))
        .unwrap_or(&fallback);
    let checks = selected["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| item["text"].as_str().or_else(|| item.as_str()))
        .map(str::to_owned)
        .take(100)
        .collect();
    let reject_bar = selected["reject_bar"]
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_owned);
    let required_evidence = selected["required_evidence_types"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .take(32)
        .collect();
    ReviewRequirements {
        checks,
        reject_bar,
        required_evidence,
        policy_revision: (policy_revision > 0).then(|| policy_revision.to_string()),
    }
}
